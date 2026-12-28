//! Key output abstraction and chord reference counting.
//!
//! The chord engine is deliberately independent of the backend. The real
//! backend (uinput) is only constructed when the user explicitly enables key
//! output; tests use [`FakeSink`] and never touch `/dev/uinput`.

use crate::keymap::KeyChord;
use std::collections::BTreeMap;
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputError {
    pub message: String,
}

impl OutputError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for OutputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for OutputError {}

impl From<std::io::Error> for OutputError {
    fn from(e: std::io::Error) -> Self {
        Self::new(format!("I/O error: {e}"))
    }
}

/// Minimal keyboard-event sink.
pub trait KeySink {
    fn press(&mut self, keycode: u16) -> Result<(), OutputError>;
    fn release(&mut self, keycode: u16) -> Result<(), OutputError>;
}

impl KeySink for Box<dyn KeySink> {
    fn press(&mut self, keycode: u16) -> Result<(), OutputError> {
        (**self).press(keycode)
    }
    fn release(&mut self, keycode: u16) -> Result<(), OutputError> {
        (**self).release(keycode)
    }
}

/// Sink used while output is disabled. It never emits anything.
#[derive(Clone, Copy, Debug, Default)]
pub struct NullSink;

impl KeySink for NullSink {
    fn press(&mut self, _keycode: u16) -> Result<(), OutputError> {
        Ok(())
    }
    fn release(&mut self, _keycode: u16) -> Result<(), OutputError> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SinkEvent {
    Press(u16),
    Release(u16),
}

/// Recording sink for tests.
#[derive(Clone, Debug, Default)]
pub struct FakeSink {
    pub events: Vec<SinkEvent>,
    pub fail_press: Option<u16>,
    pub fail_release: Option<u16>,
}

impl FakeSink {
    pub fn pressed(&self) -> Vec<u16> {
        let mut out = Vec::new();
        for event in &self.events {
            match event {
                SinkEvent::Press(code) => out.push(*code),
                SinkEvent::Release(code) => out.retain(|c| c != code),
            }
        }
        out
    }
}

impl KeySink for FakeSink {
    fn press(&mut self, keycode: u16) -> Result<(), OutputError> {
        if self.fail_press == Some(keycode) {
            self.fail_press = None;
            return Err(OutputError::new(format!("fake press failure {keycode}")));
        }
        self.events.push(SinkEvent::Press(keycode));
        Ok(())
    }

    fn release(&mut self, keycode: u16) -> Result<(), OutputError> {
        if self.fail_release == Some(keycode) {
            self.fail_release = None;
            return Err(OutputError::new(format!("fake release failure {keycode}")));
        }
        self.events.push(SinkEvent::Release(keycode));
        Ok(())
    }
}

/// Ref-counted chord output.
///
/// Two buttons may share a modifier (`Ctrl+F13` and `Ctrl+F14`): the modifier is
/// pressed once, held while either chord is held, and released only when the
/// last reference goes away. Disabling output or losing the device releases
/// everything in reverse press order.
pub struct ChordEngine<S: KeySink> {
    sink: S,
    enabled: bool,
    refs: BTreeMap<u16, u32>,
    active_order: Vec<u16>,
    held: BTreeMap<usize, KeyChord>,
}

impl<S: KeySink> ChordEngine<S> {
    pub fn new(sink: S) -> Self {
        Self {
            sink,
            enabled: false,
            refs: BTreeMap::new(),
            active_order: Vec::new(),
            held: BTreeMap::new(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn sink(&self) -> &S {
        &self.sink
    }

    pub fn sink_mut(&mut self) -> &mut S {
        &mut self.sink
    }

    pub fn active_codes(&self) -> &[u16] {
        &self.active_order
    }

    pub fn held_buttons(&self) -> impl Iterator<Item = usize> + '_ {
        self.held.keys().copied()
    }

    pub fn set_sink(&mut self, sink: S) {
        debug_assert!(self.refs.is_empty() && self.held.is_empty());
        self.sink = sink;
    }

    pub fn set_enabled(&mut self, enabled: bool) -> Result<(), OutputError> {
        if enabled == self.enabled {
            return Ok(());
        }
        if enabled {
            if !self.refs.is_empty() {
                self.release_all()?;
            }
            self.enabled = true;
            Ok(())
        } else {
            let result = self.release_all();
            self.enabled = false;
            result
        }
    }

    fn push_active(&mut self, code: u16) {
        if !self.active_order.contains(&code) {
            self.active_order.push(code);
        }
    }

    /// Release a key whose reference count is already zero. On failure the key
    /// stays in `active_order` so a later release-all can retry it.
    fn release_code(&mut self, code: u16) -> Result<(), OutputError> {
        self.refs.remove(&code);
        match self.sink.release(code) {
            Ok(()) => {
                self.active_order.retain(|c| *c != code);
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    pub fn press(&mut self, button: usize, chord: &KeyChord) -> Result<(), OutputError> {
        if !self.enabled || self.held.contains_key(&button) {
            return Ok(());
        }
        let mut touched = Vec::new();
        let mut failure = None;
        for key in chord.press_order() {
            let code = key.keycode();
            let count = self.refs.entry(code).or_insert(0);
            *count += 1;
            touched.push(code);
            if *count == 1 {
                if let Err(e) = self.sink.press(code) {
                    failure = Some(e);
                    break;
                }
                self.push_active(code);
            }
        }
        if let Some(e) = failure {
            // Undo every reference taken by this attempt, including modifiers
            // that were already held by another chord. A release is sent for
            // each key that reaches zero, even if its press reported an error:
            // that is the safe direction if the backend wrote partially.
            for code in touched.into_iter().rev() {
                let zero = {
                    let count = self.refs.get_mut(&code).expect("touched ref");
                    *count = count.saturating_sub(1);
                    *count == 0
                };
                if zero {
                    let _ = self.release_code(code);
                }
            }
            return Err(e);
        }
        self.held.insert(button, chord.clone());
        Ok(())
    }

    pub fn release(&mut self, button: usize) -> Result<(), OutputError> {
        let Some(chord) = self.held.remove(&button) else {
            return Ok(());
        };
        let mut first_error = None;
        for key in chord.release_order() {
            let code = key.keycode();
            let Some(count) = self.refs.get_mut(&code) else {
                continue;
            };
            *count = count.saturating_sub(1);
            let zero = *count == 0;
            if zero {
                if let Err(e) = self.release_code(code) {
                    if first_error.is_none() {
                        first_error = Some(e);
                    }
                }
            }
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Release every held key in reverse press order. Continues on errors so a
    /// single failing release cannot leave the remaining keys stuck.
    pub fn release_all(&mut self) -> Result<(), OutputError> {
        let order = std::mem::take(&mut self.active_order);
        let mut first_error = None;
        for code in order.into_iter().rev() {
            if let Err(e) = self.sink.release(code) {
                if first_error.is_none() {
                    first_error = Some(e);
                }
            }
        }
        self.refs.clear();
        self.held.clear();
        match first_error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::Key;

    #[test]
    fn shared_modifier_is_refcounted() {
        let mut engine = ChordEngine::new(FakeSink::default());
        engine.set_enabled(true).unwrap();
        let a = KeyChord::parse("Ctrl+F13").unwrap();
        let b = KeyChord::parse("Ctrl+F14").unwrap();
        engine.press(0, &a).unwrap();
        engine.press(1, &b).unwrap();
        assert_eq!(
            engine.sink().events,
            vec![
                SinkEvent::Press(Key::LeftCtrl.keycode()),
                SinkEvent::Press(Key::F13.keycode()),
                SinkEvent::Press(Key::F14.keycode()),
            ]
        );
        engine.release(0).unwrap();
        assert_eq!(
            engine.sink().events.last(),
            Some(&SinkEvent::Release(Key::F13.keycode()))
        );
        assert!(engine
            .sink()
            .pressed()
            .contains(&Key::LeftCtrl.keycode()));
        engine.release(1).unwrap();
        assert!(engine.sink().pressed().is_empty());
    }

    #[test]
    fn disable_releases_everything_in_reverse_order() {
        let mut engine = ChordEngine::new(FakeSink::default());
        engine.set_enabled(true).unwrap();
        engine.press(0, &KeyChord::parse("Ctrl+Shift+F13").unwrap()).unwrap();
        engine.set_enabled(false).unwrap();
        let releases: Vec<_> = engine
            .sink()
            .events
            .iter()
            .filter_map(|e| match e {
                SinkEvent::Release(c) => Some(*c),
                _ => None,
            })
            .collect();
        assert_eq!(
            releases,
            vec![
                Key::F13.keycode(),
                Key::LeftShift.keycode(),
                Key::LeftCtrl.keycode()
            ]
        );
    }

    #[test]
    fn failed_press_rolls_back_partial_chord() {
        let mut sink = FakeSink::default();
        sink.fail_press = Some(Key::F13.keycode());
        let mut engine = ChordEngine::new(sink);
        engine.set_enabled(true).unwrap();
        assert!(engine.press(0, &KeyChord::parse("Ctrl+F13").unwrap()).is_err());
        assert_eq!(
            engine.sink().events,
            vec![
                SinkEvent::Press(Key::LeftCtrl.keycode()),
                SinkEvent::Release(Key::F13.keycode()),
                SinkEvent::Release(Key::LeftCtrl.keycode()),
            ]
        );
        assert!(engine.active_codes().is_empty());
    }

    #[test]
    fn failed_press_does_not_leak_a_shared_modifier_reference() {
        let mut engine = ChordEngine::new(FakeSink::default());
        engine.set_enabled(true).unwrap();
        engine.press(0, &KeyChord::parse("Ctrl+F13").unwrap()).unwrap();
        engine.sink_mut().fail_press = Some(Key::F14.keycode());
        assert!(engine.press(1, &KeyChord::parse("Ctrl+F14").unwrap()).is_err());
        assert_eq!(engine.sink().pressed(), vec![Key::LeftCtrl.keycode(), Key::F13.keycode()]);
        engine.release(0).unwrap();
        assert!(engine.sink().pressed().is_empty());
    }
}
