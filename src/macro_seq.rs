//! Bounded, typed macro sequences.
//!
//! A macro is a short list of whitelisted key-chord taps and delays, with an
//! optional bounded whole-sequence repeat. There is deliberately no text
//! typing, shell, or arbitrary automation: every step is a validated
//! [`KeyChord`] from the same ordinary-key whitelist bindings use, so a macro
//! can only ever emit keys a normal binding could emit. Execution lives in
//! the runtime (nonblocking tick through the refcounted chord engine); this
//! module owns the data model, bounds, validation and the text form.

use crate::keymap::KeyChord;
use serde::{Deserialize, Serialize};
use std::fmt;

pub const MAX_MACRO_STEPS: usize = 32;
pub const MAX_MACRO_REPEAT: u32 = 5;
pub const MAX_MACRO_DELAY_MS: u64 = 2000;
pub const MAX_MACRO_DURATION_MS: u64 = 10_000;
/// Estimated hold time of one chord tap, used for the duration bound.
pub const MACRO_TAP_MS: u64 = 40;
pub const MAX_MACRO_NAME_LEN: usize = 32;
/// Hard cap on saved macros kept in the UI preferences.
pub const MAX_SAVED_MACROS: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum MacroStep {
    /// Press and briefly hold one validated chord, then release it.
    Chord(KeyChord),
    /// Wait this many milliseconds (1..=[`MAX_MACRO_DELAY_MS`]).
    Delay(u64),
}

impl fmt::Display for MacroStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Chord(chord) => chord.fmt(f),
            Self::Delay(ms) => write!(f, "Delay:{ms}"),
        }
    }
}

/// A named, bounded sequence. `repeat` replays the whole sequence;
/// 1 means play once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacroSequence {
    pub name: String,
    pub steps: Vec<MacroStep>,
    #[serde(default = "default_repeat")]
    pub repeat: u32,
}

fn default_repeat() -> u32 {
    1
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacroError(pub String);

impl fmt::Display for MacroError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for MacroError {}

fn err(text: impl Into<String>) -> MacroError {
    MacroError(text.into())
}

pub fn validate_macro_name(name: &str) -> Result<(), MacroError> {
    if name.is_empty() || name.chars().count() > MAX_MACRO_NAME_LEN {
        return Err(err(format!(
            "macro name must be 1-{MAX_MACRO_NAME_LEN} characters"
        )));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '-' || c == '_')
    {
        return Err(err(
            "macro name may only contain ASCII letters, digits, spaces, '-' and '_'",
        ));
    }
    Ok(())
}

impl MacroSequence {
    pub fn new(name: impl Into<String>, steps: Vec<MacroStep>) -> Self {
        Self {
            name: name.into(),
            steps,
            repeat: 1,
        }
    }

    /// Estimated wall-clock duration of one full play-through plus repeats,
    /// counting each chord tap as [`MACRO_TAP_MS`].
    pub fn estimated_duration_ms(&self) -> u64 {
        let one_pass: u64 = self
            .steps
            .iter()
            .map(|step| match step {
                MacroStep::Chord(_) => MACRO_TAP_MS,
                MacroStep::Delay(ms) => *ms,
            })
            .sum();
        one_pass.saturating_mul(self.repeat.max(1) as u64)
    }

    pub fn validate(&self) -> Result<(), MacroError> {
        validate_macro_name(&self.name)?;
        if self.steps.is_empty() {
            return Err(err("macro needs at least one step"));
        }
        if self.steps.len() > MAX_MACRO_STEPS {
            return Err(err(format!(
                "macro has {} steps; the maximum is {MAX_MACRO_STEPS}",
                self.steps.len()
            )));
        }
        if !(1..=MAX_MACRO_REPEAT).contains(&self.repeat) {
            return Err(err(format!(
                "macro repeat must be 1-{MAX_MACRO_REPEAT}, got {}",
                self.repeat
            )));
        }
        let mut chords = 0usize;
        for step in &self.steps {
            match step {
                MacroStep::Chord(_) => chords += 1,
                MacroStep::Delay(ms) => {
                    if *ms == 0 || *ms > MAX_MACRO_DELAY_MS {
                        return Err(err(format!(
                            "macro delay must be 1-{MAX_MACRO_DELAY_MS} ms, got {ms}"
                        )));
                    }
                }
            }
        }
        if chords == 0 {
            return Err(err("macro needs at least one key step"));
        }
        let duration = self.estimated_duration_ms();
        if duration > MAX_MACRO_DURATION_MS {
            return Err(err(format!(
                "macro would run about {duration} ms; the maximum is {MAX_MACRO_DURATION_MS} ms"
            )));
        }
        Ok(())
    }

    /// Parse the text form `Macro:<name>; <step>; …[; Repeat:<n>]`, where a
    /// step is a key chord (`Ctrl+F13`) or `Delay:<ms>`. Anything else —
    /// including shell-looking text — is rejected by the chord whitelist.
    pub fn parse(text: &str) -> Result<Self, MacroError> {
        let text = text.trim();
        let rest = text
            .strip_prefix("Macro:")
            .or_else(|| text.strip_prefix("macro:"))
            .ok_or_else(|| err("macro must start with 'Macro:'"))?;
        let mut segments = rest.split(';');
        let name = segments.next().unwrap_or("").trim().to_string();
        validate_macro_name(&name)?;
        let mut steps = Vec::new();
        let mut repeat = 1u32;
        for segment in segments {
            let segment = segment.trim();
            if segment.is_empty() {
                return Err(err("macro has an empty step"));
            }
            let lower = segment.to_ascii_lowercase();
            if let Some(ms) = lower
                .strip_prefix("delay:")
                .or_else(|| lower.strip_prefix("delay"))
            {
                let ms: u64 = ms
                    .trim()
                    .parse()
                    .map_err(|_| err(format!("invalid macro delay '{segment}'")))?;
                steps.push(MacroStep::Delay(ms));
            } else if let Some(n) = lower.strip_prefix("repeat:") {
                repeat = n
                    .trim()
                    .parse()
                    .map_err(|_| err(format!("invalid macro repeat '{segment}'")))?;
            } else {
                let chord = KeyChord::parse(segment)
                    .map_err(|e| err(format!("invalid macro step '{segment}': {e}")))?;
                steps.push(MacroStep::Chord(chord));
            }
        }
        let sequence = Self {
            name,
            steps,
            repeat,
        };
        sequence.validate()?;
        Ok(sequence)
    }

    pub fn steps_summary(&self) -> String {
        format!(
            "{} step{} · about {} ms{}",
            self.steps.len(),
            if self.steps.len() == 1 { "" } else { "s" },
            self.estimated_duration_ms(),
            if self.repeat > 1 {
                format!(" ×{}", self.repeat)
            } else {
                String::new()
            }
        )
    }
}

impl fmt::Display for MacroSequence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Macro:{}", self.name)?;
        for step in &self.steps {
            write!(f, "; {step}")?;
        }
        if self.repeat != 1 {
            write!(f, "; Repeat:{}", self.repeat)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(text: &str) -> MacroStep {
        MacroStep::Chord(KeyChord::parse(text).unwrap())
    }

    #[test]
    fn text_roundtrip_with_delay_and_repeat() {
        for text in [
            "Macro:Copy; Ctrl+C",
            "Macro:Save all; Ctrl+S; Delay:100; Ctrl+Shift+S",
            "Macro:Tabs; Alt+Tab; Delay:50; Alt+Tab; Repeat:3",
        ] {
            let seq = MacroSequence::parse(text).unwrap_or_else(|e| panic!("{text}: {e}"));
            assert_eq!(seq.to_string(), text, "canonical form");
            assert_eq!(MacroSequence::parse(&seq.to_string()).unwrap(), seq);
        }
    }

    #[test]
    fn json_is_tagged_and_validated() {
        let seq = MacroSequence {
            name: "Jump".into(),
            steps: vec![chord("Ctrl+F13"), MacroStep::Delay(25)],
            repeat: 2,
        };
        let json = serde_json::to_string(&seq).unwrap();
        assert_eq!(
            serde_json::from_str::<MacroSequence>(&json).unwrap(),
            seq
        );
        // Delays outside the bound still deserialize (they are plain numbers)
        // but validation rejects them; profile loading validates.
        let bad: MacroSequence =
            serde_json::from_str(&json.replace("\"value\":25", "\"value\":99999")).unwrap();
        assert!(bad.validate().is_err());
    }

    #[test]
    fn rejects_oversized_malformed_and_unsafe() {
        // Too many steps.
        let many = MacroSequence {
            name: "Big".into(),
            steps: vec![chord("F13"); MAX_MACRO_STEPS + 1],
            repeat: 1,
        };
        assert!(many.validate().is_err());
        // No chord step.
        let only_delay = MacroSequence {
            name: "Wait".into(),
            steps: vec![MacroStep::Delay(10)],
            repeat: 1,
        };
        assert!(only_delay.validate().is_err());
        // Zero / oversized delay, bad repeat, over-long total duration.
        for bad in [
            "Macro:X; Delay:0; F13",
            "Macro:X; Delay:2001; F13",
            "Macro:X; F13; Repeat:0",
            "Macro:X; F13; Repeat:6",
            "Macro:X",
            "Macro:; F13",
            "Macro:X; Shell:rm",
            "Macro:X; Ctrl+; rm -rf /",
            "Macro:X; F13;; F14",
        ] {
            assert!(MacroSequence::parse(bad).is_err(), "{bad}");
        }
        let long = MacroSequence {
            name: "Long".into(),
            steps: vec![MacroStep::Delay(2000); 6],
            repeat: 1,
        };
        // Delay-only also fails the chord rule; duration bound is checked too
        // via a chord-bearing variant:
        let long_chord = MacroSequence {
            name: "Long".into(),
            steps: {
                let mut v = vec![chord("F13")];
                v.extend(vec![MacroStep::Delay(2000); 6]);
                v
            },
            repeat: 1,
        };
        assert!(long.validate().is_err());
        assert!(long_chord.validate().is_err(), "over the duration bound");
    }
}
