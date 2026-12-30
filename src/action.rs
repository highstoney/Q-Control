//! Typed binding actions: a key chord, a group/layer/profile command, or an
//! explicit disabled/passthrough slot.
//!
//! The enum is closed. Profiles store the tagged JSON form
//! (`{"type":"key","value":"Ctrl+F13"}`) and unknown tags are rejected on load.
//! `Display`/`parse` round-trip the same text the editor shows.

use crate::keymap::{Key, KeyChord, KeymapError};
use crate::macro_seq::MacroSequence;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupAction {
    Next,
    Previous,
    Activate(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClusterAction { Next, Previous, Activate(u8) }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerAction {
    Hold(u8),
    Toggle(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileAction {
    Next,
    Previous,
}

/// Fixed desktop session operations, armed only by a physical 3-second hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionAction { Sleep, PowerOff, Reboot, Lock }
impl SessionAction {
    pub fn name(self) -> &'static str { match self { Self::Sleep => "PowerSleep", Self::PowerOff => "PowerOff", Self::Reboot => "Reboot", Self::Lock => "Lock" } }
    pub fn argv(self) -> &'static [&'static str] { match self {
        Self::Sleep => &["/usr/bin/systemctl", "--no-ask-password", "suspend"],
        Self::PowerOff => &["/usr/bin/systemctl", "--no-ask-password", "poweroff"],
        Self::Reboot => &["/usr/bin/systemctl", "--no-ask-password", "reboot"],
        Self::Lock => &["/usr/bin/loginctl", "--no-ask-password", "lock-session"],
    } }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Action {
    Key(KeyChord),
    Group(GroupAction),
    Cluster(ClusterAction),
    Layer(LayerAction),
    Profile(ProfileAction),
    /// Launch an application: exact argv, no shell, no interpolation.
    Launch(Vec<String>),
    ChatGptMicToggle,
    DiscordChatGptMicSwitch,
    Session(SessionAction),
    /// A bounded, typed sequence of key-chord taps and delays.
    Macro(MacroSequence),
    Disabled,
    Passthrough,
}

impl From<KeyChord> for Action {
    fn from(chord: KeyChord) -> Self {
        Self::Key(chord)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionError {
    Key(KeymapError),
    Invalid(String),
}

impl std::fmt::Display for ActionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Key(e) => e.fmt(f),
            Self::Invalid(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for ActionError {}

impl Action {
    /// Parse either a key chord or an action expression such as `Group:Next`,
    /// `Layer:Hold 1`, `Profile:Prev`, `Disabled` or `Passthrough`.
    pub fn parse(input: &str) -> Result<Self, ActionError> {
        let text = input.trim();
        let lower = text.to_ascii_lowercase();
        match lower.as_str() {
            "chatgpt mic toggle" => return Ok(Self::ChatGptMicToggle),
            "discord chatgpt mic switch" | "voice switch" => return Ok(Self::DiscordChatGptMicSwitch),
            "powersleep" => return Ok(Self::Session(SessionAction::Sleep)),
            "poweroff" => return Ok(Self::Session(SessionAction::PowerOff)),
            "reboot" => return Ok(Self::Session(SessionAction::Reboot)),
            "lock" => return Ok(Self::Session(SessionAction::Lock)),
            "disabled" | "off" | "none" => return Ok(Self::Disabled),
            "passthrough" | "default" | "pass" => return Ok(Self::Passthrough),
            _ => {}
        }
        if let Some(rest) = lower.strip_prefix("group:") {
            let action = match rest.trim() {
                "next" | "+" => GroupAction::Next,
                "prev" | "previous" | "-" => GroupAction::Previous,
                other => {
                    let number: u8 = other
                        .parse()
                        .map_err(|_| ActionError::Invalid(format!("invalid group '{other}'")))?;
                    if !(1..=crate::profile::MAX_GROUPS as u8).contains(&number) {
                        return Err(ActionError::Invalid(format!(
                            "group must be 1..{}",
                            crate::profile::MAX_GROUPS
                        )));
                    }
                    GroupAction::Activate(number - 1)
                }
            };
            return Ok(Self::Group(action));
        }
        if let Some(rest)=lower.strip_prefix("cluster:") {
            let action=match rest.trim() {
                "next"|"+" => ClusterAction::Next,
                "prev"|"previous"|"-" => ClusterAction::Previous,
                other => {
                    let n:u8=other.parse().map_err(|_|ActionError::Invalid("invalid cluster".into()))?;
                    if !(1..=crate::profile::MAX_CLUSTERS as u8).contains(&n) {return Err(ActionError::Invalid(format!("cluster must be 1..{}",crate::profile::MAX_CLUSTERS)));}
                    ClusterAction::Activate(n-1)
                }
            };
            return Ok(Self::Cluster(action));
        }
        if let Some(rest) = lower.strip_prefix("layer:") {
            let rest = rest.trim();
            let (verb, number) = if let Some(number) = rest.strip_prefix("hold") {
                ("hold", number)
            } else if let Some(number) = rest.strip_prefix("toggle") {
                ("toggle", number)
            } else {
                return Err(ActionError::Invalid(format!(
                    "layer action '{rest}' (use Hold N or Toggle N)"
                )));
            };
            let number: u8 = number
                .trim()
                .parse()
                .map_err(|_| ActionError::Invalid(format!("invalid layer number '{number}'")))?;
            if !(1..=crate::profile::LAYER_COUNT as u8).contains(&number) {
                return Err(ActionError::Invalid(format!(
                    "layer must be 1..{}",
                    crate::profile::LAYER_COUNT
                )));
            }
            return Ok(Self::Layer(match verb {
                "hold" => LayerAction::Hold(number - 1),
                _ => LayerAction::Toggle(number - 1),
            }));
        }
        if lower.starts_with("macro:") {
            return MacroSequence::parse(text)
                .map(Self::Macro)
                .map_err(|e| ActionError::Invalid(e.to_string()));
        }
        if lower.starts_with("launch:") {
            // Take the tail from the original text so argv keeps its case.
            let argv = split_launch_args(&text["launch:".len()..]);
            if argv.is_empty() || argv[0].is_empty() {
                return Err(ActionError::Invalid(
                    "launch needs a program, e.g. Launch:firefox".into(),
                ));
            }
            if argv.iter().any(|arg| arg.contains('\0')) {
                return Err(ActionError::Invalid("launch argument contains NUL".into()));
            }
            return Ok(Self::Launch(argv));
        }
        if let Some(rest) = lower.strip_prefix("profile:") {
            let action = match rest.trim() {
                "next" | "+" => ProfileAction::Next,
                "prev" | "previous" | "-" => ProfileAction::Previous,
                other => {
                    return Err(ActionError::Invalid(format!(
                        "invalid profile action '{other}'"
                    )))
                }
            };
            return Ok(Self::Profile(action));
        }
        KeyChord::parse(text)
            .map(Self::Key)
            .map_err(ActionError::Key)
    }

    /// Invariants serde cannot express on its own (macro bounds).
    pub fn validate(&self) -> Result<(), ActionError> {
        if let Self::Macro(sequence) = self {
            sequence
                .validate()
                .map_err(|e| ActionError::Invalid(e.to_string()))?;
        }
        if let Self::Cluster(ClusterAction::Activate(n))=self {if *n as usize>=crate::profile::MAX_CLUSTERS{return Err(ActionError::Invalid("cluster index out of bounds".into()));}}
        Ok(())
    }

    pub fn key(&self) -> Option<&KeyChord> {
        match self {
            Self::Key(chord) => Some(chord),
            _ => None,
        }
    }

    /// `Passthrough` keeps the control's default mouse function; everything
    /// else consumes the press.
    pub fn consumes_press(&self) -> bool {
        !matches!(self, Self::Passthrough)
    }

    /// Compact tile/status label.
    pub fn short_label(&self) -> String {
        match self {
            Self::Key(chord) => {
                if chord.keys().len() == 1 {
                    short_key(chord.keys()[0]).unwrap_or_else(|| chord.to_string())
                } else {
                    chord.to_string()
                }
            }
            Self::Group(GroupAction::Next) => "GROUP +".into(),
            Self::Group(GroupAction::Previous) => "GROUP -".into(),
            Self::Group(GroupAction::Activate(n)) => format!("GROUP {}", n + 1),
            Self::Cluster(ClusterAction::Next) => "CLUSTER +".into(),
            Self::Cluster(ClusterAction::Previous) => "CLUSTER -".into(),
            Self::Cluster(ClusterAction::Activate(n)) => format!("CLUSTER {}",n+1),
            Self::Layer(LayerAction::Hold(n)) => format!("HOLD L{}", n + 1),
            Self::Layer(LayerAction::Toggle(n)) => format!("TOGGLE L{}", n + 1),
            Self::Profile(ProfileAction::Next) => "PROFILE +".into(),
            Self::Profile(ProfileAction::Previous) => "PROFILE -".into(),
            Self::Launch(argv) => {
                if let Some(label) = crate::soundboard::short_label(argv) { return label; }
                let program = argv
                    .first()
                    .map(|arg| {
                        std::path::Path::new(arg)
                            .file_name()
                            .map(|name| name.to_string_lossy().to_string())
                            .unwrap_or_else(|| arg.clone())
                    })
                    .unwrap_or_else(|| "app".into());
                format!("LAUNCH {program}")
            }
            Self::ChatGptMicToggle => "GPT MIC".into(),
            Self::DiscordChatGptMicSwitch => "VOICE SWITCH".into(),
            Self::Session(action) => format!("{} · 3s", action.name()),
            Self::Macro(sequence) => format!("MACRO {}", sequence.name),
            Self::Disabled => "DISABLED".into(),
            Self::Passthrough => "DEFAULT".into(),
        }
    }
}

impl std::fmt::Display for Action {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Key(chord) => chord.fmt(f),
            Self::Group(GroupAction::Next) => f.write_str("Group:Next"),
            Self::Group(GroupAction::Previous) => f.write_str("Group:Prev"),
            Self::Group(GroupAction::Activate(n)) => write!(f, "Group:{}", n + 1),
            Self::Cluster(ClusterAction::Next) => f.write_str("Cluster:Next"),
            Self::Cluster(ClusterAction::Previous) => f.write_str("Cluster:Prev"),
            Self::Cluster(ClusterAction::Activate(n)) => write!(f,"Cluster:{}",n+1),
            Self::Layer(LayerAction::Hold(n)) => write!(f, "Layer:Hold {}", n + 1),
            Self::Layer(LayerAction::Toggle(n)) => write!(f, "Layer:Toggle {}", n + 1),
            Self::Profile(ProfileAction::Next) => f.write_str("Profile:Next"),
            Self::Profile(ProfileAction::Previous) => f.write_str("Profile:Prev"),
            Self::Launch(argv) => {
                f.write_str("Launch:")?;
                for (index, arg) in argv.iter().enumerate() {
                    if index > 0 {
                        f.write_str(" ")?;
                    }
                    f.write_str(&quote_arg(arg))?;
                }
                Ok(())
            }
            Self::ChatGptMicToggle => f.write_str("ChatGPT Mic Toggle"),
            Self::DiscordChatGptMicSwitch => f.write_str("Discord ChatGPT Mic Switch"),
            Self::Session(action) => f.write_str(action.name()),
            Self::Macro(sequence) => sequence.fmt(f),
            Self::Disabled => f.write_str("Disabled"),
            Self::Passthrough => f.write_str("Passthrough"),
        }
    }
}

/// Split the argv tail of a `Launch:` action: whitespace separates arguments,
/// double quotes group, and backslash escapes the next character.
pub fn split_launch_args(text: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut quoted = false;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    current.push(next);
                    started = true;
                }
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        args.push(current);
    }
    args
}

/// Quote one argv element for the editable `Launch:` text form.
pub fn quote_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_string();
    }
    if arg
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '"' | '\\'))
    {
        let escaped = arg.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        arg.to_string()
    }
}

fn short_key(key: Key) -> Option<String> {
    let label = match key {
        Key::MediaPlayPause => "PLAY/PAUSE",
        Key::MediaNext => "NEXT",
        Key::MediaPrevious => "PREV",
        Key::MediaStop => "STOP",
        Key::VolumeUp => "VOL+",
        Key::VolumeDown => "VOL-",
        Key::Mute => "MUTE",
        Key::MicMute => "MIC",
        Key::BrightnessUp => "BRI+",
        Key::BrightnessDown => "BRI-",
        Key::BrowserBack => "BACK",
        Key::BrowserForward => "FWD",
        Key::BrowserRefresh => "REFRESH",
        Key::BrowserHome => "HOME",
        Key::BrowserSearch => "SEARCH",
        Key::BrowserFavourites => "FAV",
        Key::AppCalculator => "CALC",
        Key::AppMail => "MAIL",
        Key::AppFiles => "FILES",
        Key::AppComputer => "PC",
        Key::Help => "HELP",
        _ => return None,
    };
    Some(label.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_roundtrips() {
        for text in [
            "Ctrl+Shift+F13",
            "MediaPlayPause",
            "ChatGPT Mic Toggle",
            "Discord ChatGPT Mic Switch",
            "PowerSleep", "PowerOff", "Reboot", "Lock",
            "Group:Next",
            "Group:Prev",
            "Group:2",
            "Layer:Hold 1",
            "Layer:Toggle 3",
            "Profile:Next",
            "Profile:Prev",
            "Launch:firefox --new-window",
            "Macro:Copy; Ctrl+C",
            "Macro:Tabs; Alt+Tab; Delay:50; Repeat:2",
            "Disabled",
            "Passthrough",
        ] {
            let action = Action::parse(text).unwrap_or_else(|e| panic!("{text}: {e}"));
            assert_eq!(action.to_string(), text, "canonical form");
            assert_eq!(Action::parse(&action.to_string()).unwrap(), action);
        }
    }

    #[test]
    fn rejects_unknown_and_out_of_range() {
        for bad in [
            "",
            "Hyper+F13",
            "Group:13",
            "Layer:Hold 9",
            "Profile:Sideways",
            "Launch:",
        ] {
            assert!(Action::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn json_is_tagged_and_strict() {
        let json = serde_json::to_string(&Action::Key(KeyChord::parse("Ctrl+F13").unwrap())).unwrap();
        assert_eq!(json, r#"{"type":"key","value":"Ctrl+F13"}"#);
        let json = serde_json::to_string(&Action::Group(GroupAction::Next)).unwrap();
        assert_eq!(json, r#"{"type":"group","value":"next"}"#);
        assert_eq!(
            serde_json::from_str::<Action>(r#"{"type":"layer","value":{"hold":0}}"#).unwrap(),
            Action::Layer(LayerAction::Hold(0))
        );
        assert!(serde_json::from_str::<Action>(r#"{"type":"shell","value":"rm"}"#).is_err());
        assert!(serde_json::from_str::<Action>(r#"{"type":"key","value":"Hyper+F13"}"#).is_err());
        let json = serde_json::to_string(&Action::Launch(vec!["firefox".into()])).unwrap();
        assert_eq!(json, r#"{"type":"launch","value":["firefox"]}"#);
        assert_eq!(
            serde_json::from_str::<Action>(&json).unwrap(),
            Action::Launch(vec!["firefox".into()])
        );
    }

    #[test]
    fn short_labels_are_compact() {
        assert_eq!(Action::parse("MediaPlayPause").unwrap().short_label(), "PLAY/PAUSE");
        assert_eq!(Action::parse("Group:Next").unwrap().short_label(), "GROUP +");
        assert_eq!(Action::parse("Layer:Hold 2").unwrap().short_label(), "HOLD L2");
        assert_eq!(Action::parse("Ctrl+F13").unwrap().short_label(), "Ctrl+F13");
        assert_eq!(
            Action::parse("Launch:/usr/bin/firefox --new-window")
                .unwrap()
                .short_label(),
            "LAUNCH firefox"
        );
    }
}
