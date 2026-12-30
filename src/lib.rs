//! Q Control: clean-room Linux side-button mapper for the Corsair Scimitar.
//!
//! The crate is split into a testable core (`keymap`, `profile`, `input`,
//! `output`, `usb`, `detect`, `lighting`, `session`, `runtime`) and an egui
//! front end. Real device access is confined to the hidraw control backend and
//! the explicitly enabled uinput keyboard backend.

pub mod action;
pub mod app;
pub mod apps;
mod chatgpt;
pub mod detect;
pub mod eventlog;
pub mod input;
pub mod legacy_ckb;
pub mod ipc;
pub mod keymap;
pub mod lighting;
pub mod output;
pub mod profile;
pub mod runtime;
pub mod selftest;
pub mod session;
pub mod macro_seq;
pub mod signals;
pub mod tray;
pub mod uinput;
pub mod update;
pub mod usb;

/// Twelve physical side buttons.
pub const SIDE_BUTTON_COUNT: usize = 12;/// The DPI button is the thirteenth mappable control.
pub const DPI_CONTROL: usize = SIDE_BUTTON_COUNT;
/// Twelve side buttons plus the DPI button.
pub const CONTROL_COUNT: usize = SIDE_BUTTON_COUNT + 1;

/// Human label for a control index: `B1`..`B12`, then `DPI`.
pub fn control_label(index: usize) -> String {
    if index == DPI_CONTROL {
        "DPI".to_string()
    } else {
        format!("B{}", index + 1)
    }
}

/// Which channel this process runs as. The dev copy shares all code but has
/// its own identity, settings directory, lock file and launcher, so a change
/// can be tried in Q Dev first and only then promoted to Q Control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Stable,
    Dev,
}

static CHANNEL: std::sync::OnceLock<Channel> = std::sync::OnceLock::new();

/// Record the channel once, from the entry point (`argv[0]` or `--dev`).
pub fn set_channel(channel: Channel) {
    let _ = CHANNEL.set(channel);
}

/// The channel of this process; stable unless the entry point said otherwise.
pub fn channel() -> Channel {
    CHANNEL.get().copied().unwrap_or(Channel::Stable)
}

impl Channel {
    /// Machine id: window app id, config directory, lock file, log folder.
    pub fn app_id(self) -> &'static str {
        match self {
            Channel::Stable => "q-control",
            Channel::Dev => "q-dev",
        }
    }

    /// Human name shown in the title bar and launcher.
    pub fn app_name(self) -> &'static str {
        match self {
            Channel::Stable => "Q Control",
            Channel::Dev => "Q Control DEV",
        }
    }
}

mod soundboard;
