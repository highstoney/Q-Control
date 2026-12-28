//! Ordinary keyboard chords: parsing, validation, canonical ordering and
//! Linux input keycodes.
//!
//! Only a fixed whitelist of ordinary keys is accepted. There is no text,
//! shell, macro or sequence support: a mapping is at most one non-modifier key
//! plus four modifiers.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeSet;
use std::fmt;

/// Every key this application knows how to emit.
///
/// The list is deliberately closed: unknown names are rejected by the parser.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Key {
    // Modifiers
    LeftCtrl,
    LeftShift,
    LeftAlt,
    LeftMeta,
    // Function keys
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    F13,
    F14,
    F15,
    F16,
    F17,
    F18,
    F19,
    F20,
    F21,
    F22,
    F23,
    F24,
    // Letters
    A,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    // Digits
    Num0,
    Num1,
    Num2,
    Num3,
    Num4,
    Num5,
    Num6,
    Num7,
    Num8,
    Num9,
    // Editing / navigation / punctuation
    Escape,
    Tab,
    CapsLock,
    Space,
    Enter,
    Backspace,
    Insert,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    Minus,
    Equal,
    LeftBracket,
    RightBracket,
    Semicolon,
    Apostrophe,
    Grave,
    Backslash,
    Comma,
    Period,
    Slash,
    // Media, browser, app and system keys
    MediaPlayPause,
    MediaNext,
    MediaPrevious,
    MediaStop,
    VolumeUp,
    VolumeDown,
    Mute,
    MicMute,
    BrightnessUp,
    BrightnessDown,
    BrowserBack,
    BrowserForward,
    BrowserRefresh,
    BrowserHome,
    BrowserSearch,
    BrowserFavourites,
    AppCalculator,
    AppMail,
    AppFiles,
    AppComputer,
    Help,
}

struct ExtraKey {
    key: Key,
    name: &'static str,
    code: u16,
    aliases: &'static [&'static str],
}

const EXTRA_KEYS: &[ExtraKey] = &[
    ExtraKey { key: Key::MediaPlayPause, name: "MediaPlayPause", code: 164, aliases: &["playpause", "play", "mediaplay"] },
    ExtraKey { key: Key::MediaNext, name: "MediaNext", code: 163, aliases: &["next", "nexttrack"] },
    ExtraKey { key: Key::MediaPrevious, name: "MediaPrevious", code: 165, aliases: &["previous", "prev", "prevtrack"] },
    ExtraKey { key: Key::MediaStop, name: "MediaStop", code: 166, aliases: &["stop"] },
    ExtraKey { key: Key::VolumeUp, name: "VolumeUp", code: 115, aliases: &["volup", "vol+"] },
    ExtraKey { key: Key::VolumeDown, name: "VolumeDown", code: 114, aliases: &["voldown", "vol-"] },
    ExtraKey { key: Key::Mute, name: "Mute", code: 113, aliases: &["volumemute"] },
    ExtraKey { key: Key::MicMute, name: "MicMute", code: 248, aliases: &["microphonemute"] },
    ExtraKey { key: Key::BrightnessUp, name: "BrightnessUp", code: 225, aliases: &["bright+", "brup"] },
    ExtraKey { key: Key::BrightnessDown, name: "BrightnessDown", code: 224, aliases: &["bright-", "brdown"] },
    ExtraKey { key: Key::BrowserBack, name: "BrowserBack", code: 158, aliases: &["back"] },
    ExtraKey { key: Key::BrowserForward, name: "BrowserForward", code: 159, aliases: &["forward"] },
    ExtraKey { key: Key::BrowserRefresh, name: "BrowserRefresh", code: 173, aliases: &["refresh"] },
    ExtraKey { key: Key::BrowserHome, name: "BrowserHome", code: 172, aliases: &["homepage"] },
    ExtraKey { key: Key::BrowserSearch, name: "BrowserSearch", code: 217, aliases: &["search"] },
    ExtraKey { key: Key::BrowserFavourites, name: "BrowserFavourites", code: 156, aliases: &["bookmarks", "favorites"] },
    ExtraKey { key: Key::AppCalculator, name: "AppCalculator", code: 140, aliases: &["calculator", "calc"] },
    ExtraKey { key: Key::AppMail, name: "AppMail", code: 155, aliases: &["mail", "email"] },
    ExtraKey { key: Key::AppFiles, name: "AppFiles", code: 144, aliases: &["files", "filemanager"] },
    ExtraKey { key: Key::AppComputer, name: "AppComputer", code: 157, aliases: &["computer", "mycomputer"] },
    ExtraKey { key: Key::Help, name: "Help", code: 138, aliases: &["helpm"] },
];

/// Every key the application can emit, including media/browser/app keys.
pub fn all_keys() -> impl Iterator<Item = Key> {
    ALL_KEYS
        .iter()
        .copied()
        .chain(EXTRA_KEYS.iter().map(|extra| extra.key))
}

/// All supported keys, in a stable order. Used to register uinput key bits.
pub const ALL_KEYS: &[Key] = &[
    Key::LeftCtrl,
    Key::LeftShift,
    Key::LeftAlt,
    Key::LeftMeta,
    Key::F1,
    Key::F2,
    Key::F3,
    Key::F4,
    Key::F5,
    Key::F6,
    Key::F7,
    Key::F8,
    Key::F9,
    Key::F10,
    Key::F11,
    Key::F12,
    Key::F13,
    Key::F14,
    Key::F15,
    Key::F16,
    Key::F17,
    Key::F18,
    Key::F19,
    Key::F20,
    Key::F21,
    Key::F22,
    Key::F23,
    Key::F24,
    Key::A,
    Key::B,
    Key::C,
    Key::D,
    Key::E,
    Key::F,
    Key::G,
    Key::H,
    Key::I,
    Key::J,
    Key::K,
    Key::L,
    Key::M,
    Key::N,
    Key::O,
    Key::P,
    Key::Q,
    Key::R,
    Key::S,
    Key::T,
    Key::U,
    Key::V,
    Key::W,
    Key::X,
    Key::Y,
    Key::Z,
    Key::Num0,
    Key::Num1,
    Key::Num2,
    Key::Num3,
    Key::Num4,
    Key::Num5,
    Key::Num6,
    Key::Num7,
    Key::Num8,
    Key::Num9,
    Key::Escape,
    Key::Tab,
    Key::CapsLock,
    Key::Space,
    Key::Enter,
    Key::Backspace,
    Key::Insert,
    Key::Delete,
    Key::Home,
    Key::End,
    Key::PageUp,
    Key::PageDown,
    Key::Up,
    Key::Down,
    Key::Left,
    Key::Right,
    Key::Minus,
    Key::Equal,
    Key::LeftBracket,
    Key::RightBracket,
    Key::Semicolon,
    Key::Apostrophe,
    Key::Grave,
    Key::Backslash,
    Key::Comma,
    Key::Period,
    Key::Slash,
];

impl Key {
    /// Canonical display name.
    pub fn name(self) -> &'static str {
        match self {
            Key::LeftCtrl => "Ctrl",
            Key::LeftShift => "Shift",
            Key::LeftAlt => "Alt",
            Key::LeftMeta => "Meta",
            Key::F1 => "F1",
            Key::F2 => "F2",
            Key::F3 => "F3",
            Key::F4 => "F4",
            Key::F5 => "F5",
            Key::F6 => "F6",
            Key::F7 => "F7",
            Key::F8 => "F8",
            Key::F9 => "F9",
            Key::F10 => "F10",
            Key::F11 => "F11",
            Key::F12 => "F12",
            Key::F13 => "F13",
            Key::F14 => "F14",
            Key::F15 => "F15",
            Key::F16 => "F16",
            Key::F17 => "F17",
            Key::F18 => "F18",
            Key::F19 => "F19",
            Key::F20 => "F20",
            Key::F21 => "F21",
            Key::F22 => "F22",
            Key::F23 => "F23",
            Key::F24 => "F24",
            Key::A => "A",
            Key::B => "B",
            Key::C => "C",
            Key::D => "D",
            Key::E => "E",
            Key::F => "F",
            Key::G => "G",
            Key::H => "H",
            Key::I => "I",
            Key::J => "J",
            Key::K => "K",
            Key::L => "L",
            Key::M => "M",
            Key::N => "N",
            Key::O => "O",
            Key::P => "P",
            Key::Q => "Q",
            Key::R => "R",
            Key::S => "S",
            Key::T => "T",
            Key::U => "U",
            Key::V => "V",
            Key::W => "W",
            Key::X => "X",
            Key::Y => "Y",
            Key::Z => "Z",
            Key::Num0 => "0",
            Key::Num1 => "1",
            Key::Num2 => "2",
            Key::Num3 => "3",
            Key::Num4 => "4",
            Key::Num5 => "5",
            Key::Num6 => "6",
            Key::Num7 => "7",
            Key::Num8 => "8",
            Key::Num9 => "9",
            Key::Escape => "Escape",
            Key::Tab => "Tab",
            Key::CapsLock => "CapsLock",
            Key::Space => "Space",
            Key::Enter => "Enter",
            Key::Backspace => "Backspace",
            Key::Insert => "Insert",
            Key::Delete => "Delete",
            Key::Home => "Home",
            Key::End => "End",
            Key::PageUp => "PageUp",
            Key::PageDown => "PageDown",
            Key::Up => "Up",
            Key::Down => "Down",
            Key::Left => "Left",
            Key::Right => "Right",
            Key::Minus => "Minus",
            Key::Equal => "Equal",
            Key::LeftBracket => "LeftBracket",
            Key::RightBracket => "RightBracket",
            Key::Semicolon => "Semicolon",
            Key::Apostrophe => "Apostrophe",
            Key::Grave => "Grave",
            Key::Backslash => "Backslash",
            Key::Comma => "Comma",
            Key::Period => "Period",
            Key::Slash => "Slash",
            _ => self.extra().expect("every key has a name").name,
        }
    }

    fn extra(self) -> Option<&'static ExtraKey> {
        EXTRA_KEYS.iter().find(|extra| extra.key == self)
    }

    /// Linux `input-event-codes.h` keycode.
    pub fn keycode(self) -> u16 {
        match self {
            Key::LeftCtrl => 29,
            Key::LeftShift => 42,
            Key::LeftAlt => 56,
            Key::LeftMeta => 125,
            Key::F1 => 59,
            Key::F2 => 60,
            Key::F3 => 61,
            Key::F4 => 62,
            Key::F5 => 63,
            Key::F6 => 64,
            Key::F7 => 65,
            Key::F8 => 66,
            Key::F9 => 67,
            Key::F10 => 68,
            Key::F11 => 87,
            Key::F12 => 88,
            Key::F13 => 183,
            Key::F14 => 184,
            Key::F15 => 185,
            Key::F16 => 186,
            Key::F17 => 187,
            Key::F18 => 188,
            Key::F19 => 189,
            Key::F20 => 190,
            Key::F21 => 191,
            Key::F22 => 192,
            Key::F23 => 193,
            Key::F24 => 194,
            Key::A => 30,
            Key::B => 48,
            Key::C => 46,
            Key::D => 32,
            Key::E => 18,
            Key::F => 33,
            Key::G => 34,
            Key::H => 35,
            Key::I => 23,
            Key::J => 36,
            Key::K => 37,
            Key::L => 38,
            Key::M => 50,
            Key::N => 49,
            Key::O => 24,
            Key::P => 25,
            Key::Q => 16,
            Key::R => 19,
            Key::S => 31,
            Key::T => 20,
            Key::U => 22,
            Key::V => 47,
            Key::W => 17,
            Key::X => 45,
            Key::Y => 21,
            Key::Z => 44,
            Key::Num0 => 11,
            Key::Num1 => 2,
            Key::Num2 => 3,
            Key::Num3 => 4,
            Key::Num4 => 5,
            Key::Num5 => 6,
            Key::Num6 => 7,
            Key::Num7 => 8,
            Key::Num8 => 9,
            Key::Num9 => 10,
            Key::Escape => 1,
            Key::Tab => 15,
            Key::CapsLock => 58,
            Key::Space => 57,
            Key::Enter => 28,
            Key::Backspace => 14,
            Key::Insert => 110,
            Key::Delete => 111,
            Key::Home => 102,
            Key::End => 107,
            Key::PageUp => 104,
            Key::PageDown => 109,
            Key::Up => 103,
            Key::Down => 108,
            Key::Left => 105,
            Key::Right => 106,
            Key::Minus => 12,
            Key::Equal => 13,
            Key::LeftBracket => 26,
            Key::RightBracket => 27,
            Key::Semicolon => 39,
            Key::Apostrophe => 40,
            Key::Grave => 41,
            Key::Backslash => 43,
            Key::Comma => 51,
            Key::Period => 52,
            Key::Slash => 53,
            _ => self.extra().expect("every key has a keycode").code,
        }
    }

    pub fn is_modifier(self) -> bool {
        matches!(
            self,
            Key::LeftCtrl | Key::LeftShift | Key::LeftAlt | Key::LeftMeta
        )
    }

    fn modifier_rank(self) -> Option<u8> {
        match self {
            Key::LeftCtrl => Some(0),
            Key::LeftShift => Some(1),
            Key::LeftAlt => Some(2),
            Key::LeftMeta => Some(3),
            _ => None,
        }
    }

    /// Parse one canonical key name or alias (used by the UI key capture).
    pub fn from_name(name: &str) -> Option<Key> {
        Self::parse_token(name)
    }

    fn parse_token(token: &str) -> Option<Key> {
        let lower = token.trim().to_ascii_lowercase();
        let key = match lower.as_str() {
            "ctrl" | "control" => Key::LeftCtrl,
            "shift" => Key::LeftShift,
            "alt" | "option" => Key::LeftAlt,
            "meta" | "super" | "win" | "windows" | "cmd" | "command" => Key::LeftMeta,
            "esc" | "escape" => Key::Escape,
            "tab" => Key::Tab,
            "caps" | "capslock" => Key::CapsLock,
            "space" | "spacebar" => Key::Space,
            "enter" | "return" => Key::Enter,
            "backspace" | "bksp" => Key::Backspace,
            "insert" | "ins" => Key::Insert,
            "delete" | "del" => Key::Delete,
            "home" => Key::Home,
            "end" => Key::End,
            "pageup" | "pgup" => Key::PageUp,
            "pagedown" | "pgdn" | "pgdown" => Key::PageDown,
            "up" | "arrowup" => Key::Up,
            "down" | "arrowdown" => Key::Down,
            "left" | "arrowleft" => Key::Left,
            "right" | "arrowright" => Key::Right,
            "minus" | "-" => Key::Minus,
            "equal" | "=" => Key::Equal,
            "leftbracket" | "[" | "lbracket" => Key::LeftBracket,
            "rightbracket" | "]" | "rbracket" => Key::RightBracket,
            "semicolon" | ";" => Key::Semicolon,
            "apostrophe" | "'" | "quote" => Key::Apostrophe,
            "grave" | "`" | "backtick" => Key::Grave,
            "backslash" | "\\" => Key::Backslash,
            "comma" | "," => Key::Comma,
            "period" | "dot" | "." => Key::Period,
            "slash" | "/" => Key::Slash,
            _ => {
                if let Some(extra) = EXTRA_KEYS.iter().find(|extra| {
                    extra.name.eq_ignore_ascii_case(&lower)
                        || extra
                            .aliases
                            .iter()
                            .any(|alias| alias.eq_ignore_ascii_case(&lower))
                }) {
                    return Some(extra.key);
                }
                if let Some(rest) = lower.strip_prefix('f') {
                    if let Ok(n) = rest.parse::<u8>() {
                        return f_key(n);
                    }
                }
                if lower.len() == 1 {
                    let ch = lower.chars().next()?;
                    if ch.is_ascii_alphabetic() {
                        return letter(ch.to_ascii_uppercase());
                    }
                    if let Some(d) = ch.to_digit(10) {
                        return digit(d as u8);
                    }
                }
                return None;
            }
        };
        Some(key)
    }
}

fn f_key(n: u8) -> Option<Key> {
    const F_KEYS: [Key; 24] = [
        Key::F1,
        Key::F2,
        Key::F3,
        Key::F4,
        Key::F5,
        Key::F6,
        Key::F7,
        Key::F8,
        Key::F9,
        Key::F10,
        Key::F11,
        Key::F12,
        Key::F13,
        Key::F14,
        Key::F15,
        Key::F16,
        Key::F17,
        Key::F18,
        Key::F19,
        Key::F20,
        Key::F21,
        Key::F22,
        Key::F23,
        Key::F24,
    ];
    if (1..=24).contains(&n) {
        Some(F_KEYS[(n - 1) as usize])
    } else {
        None
    }
}

fn letter(ch: char) -> Option<Key> {
    Some(match ch {
        'A' => Key::A,
        'B' => Key::B,
        'C' => Key::C,
        'D' => Key::D,
        'E' => Key::E,
        'F' => Key::F,
        'G' => Key::G,
        'H' => Key::H,
        'I' => Key::I,
        'J' => Key::J,
        'K' => Key::K,
        'L' => Key::L,
        'M' => Key::M,
        'N' => Key::N,
        'O' => Key::O,
        'P' => Key::P,
        'Q' => Key::Q,
        'R' => Key::R,
        'S' => Key::S,
        'T' => Key::T,
        'U' => Key::U,
        'V' => Key::V,
        'W' => Key::W,
        'X' => Key::X,
        'Y' => Key::Y,
        'Z' => Key::Z,
        _ => return None,
    })
}

fn digit(d: u8) -> Option<Key> {
    Some(match d {
        0 => Key::Num0,
        1 => Key::Num1,
        2 => Key::Num2,
        3 => Key::Num3,
        4 => Key::Num4,
        5 => Key::Num5,
        6 => Key::Num6,
        7 => Key::Num7,
        8 => Key::Num8,
        9 => Key::Num9,
        _ => return None,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeymapError {
    Empty,
    TooManyKeys,
    UnknownKey(String),
    DuplicateKey(String),
    NoMainKey,
    MultipleMainKeys,
}

impl fmt::Display for KeymapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeymapError::Empty => write!(f, "chord is empty"),
            KeymapError::TooManyKeys => write!(f, "chord has too many keys (max 4 modifiers + 1 key)"),
            KeymapError::UnknownKey(k) => write!(f, "unsupported key '{k}'"),
            KeymapError::DuplicateKey(k) => write!(f, "duplicate key '{k}'"),
            KeymapError::NoMainKey => write!(f, "chord needs one non-modifier key"),
            KeymapError::MultipleMainKeys => {
                write!(f, "chord has more than one non-modifier key")
            }
        }
    }
}

impl std::error::Error for KeymapError {}

/// A validated, canonically ordered key chord.
///
/// Construction through [`KeyChord::parse`] (or serde, which parses a string)
/// guarantees the invariants: one non-modifier key, unique keys, modifiers
/// first in a fixed order.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct KeyChord {
    keys: Vec<Key>,
}

impl KeyChord {
    pub fn parse(input: &str) -> Result<Self, KeymapError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(KeymapError::Empty);
        }
        let mut modifiers = Vec::new();
        let mut main = None;
        let mut seen = BTreeSet::new();
        for token in trimmed.split('+') {
            let token = token.trim();
            if token.is_empty() {
                return Err(KeymapError::UnknownKey(String::new()));
            }
            let key = Key::parse_token(token)
                .ok_or_else(|| KeymapError::UnknownKey(token.to_string()))?;
            if !seen.insert(key) {
                return Err(KeymapError::DuplicateKey(key.name().to_string()));
            }
            if key.is_modifier() {
                modifiers.push(key);
            } else if main.replace(key).is_some() {
                return Err(KeymapError::MultipleMainKeys);
            }
        }
        let main = main.ok_or(KeymapError::NoMainKey)?;
        if modifiers.len() + 1 > 5 {
            return Err(KeymapError::TooManyKeys);
        }
        modifiers.sort_by_key(|k| k.modifier_rank().unwrap_or(u8::MAX));
        let mut keys = modifiers;
        keys.push(main);
        Ok(Self { keys })
    }

    pub fn keys(&self) -> &[Key] {
        &self.keys
    }

    pub fn press_order(&self) -> impl Iterator<Item = Key> + '_ {
        self.keys.iter().copied()
    }

    pub fn release_order(&self) -> impl Iterator<Item = Key> + '_ {
        self.keys.iter().rev().copied()
    }

    pub fn keycodes(&self) -> Vec<u16> {
        self.keys.iter().map(|k| k.keycode()).collect()
    }
}

impl fmt::Display for KeyChord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, key) in self.keys.iter().enumerate() {
            if i > 0 {
                f.write_str("+")?;
            }
            f.write_str(key.name())?;
        }
        Ok(())
    }
}

impl Serialize for KeyChord {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for KeyChord {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        KeyChord::parse(&text).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_canonicalizes() {
        let chord = KeyChord::parse("f13+shift+ctrl").unwrap();
        assert_eq!(chord.to_string(), "Ctrl+Shift+F13");
        assert_eq!(
            chord.press_order().collect::<Vec<_>>(),
            vec![Key::LeftCtrl, Key::LeftShift, Key::F13]
        );
        assert_eq!(
            chord.release_order().collect::<Vec<_>>(),
            vec![Key::F13, Key::LeftShift, Key::LeftCtrl]
        );
    }

    #[test]
    fn rejects_non_ordinary_chords() {
        for bad in [
            "",
            "Ctrl",
            "Ctrl+Shift",
            "Ctrl+F13+Alt+F14",
            "F13+F13",
            "Ctrl+; rm -rf /",
            "F25",
            "Hyper+F13",
        ] {
            assert!(KeyChord::parse(bad).is_err(), "expected rejection: {bad}");
        }
    }

    #[test]
    fn all_keys_have_unique_keycodes_and_names() {
        let mut codes = BTreeSet::new();
        for key in all_keys() {
            assert!(codes.insert(key.keycode()), "duplicate keycode for {key:?}");
            if key.is_modifier() {
                continue;
            }
            let chord = KeyChord::parse(key.name()).unwrap();
            assert_eq!(chord.keys(), &[key], "name roundtrip for {key:?}");
        }
        assert_eq!(codes.len(), all_keys().count());
    }

    #[test]
    fn serde_roundtrip_is_validated() {
        let chord = KeyChord::parse("Ctrl+F13").unwrap();
        let json = serde_json::to_string(&chord).unwrap();
        assert_eq!(json, "\"Ctrl+F13\"");
        let back: KeyChord = serde_json::from_str(&json).unwrap();
        assert_eq!(back, chord);
        assert!(serde_json::from_str::<KeyChord>("\"Ctrl+rm\"").is_err());
    }
}
