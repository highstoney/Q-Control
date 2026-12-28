//! Append-only event log for troubleshooting and bug reports.
//!
//! Every event shown in the app's event log is also appended here, so a user
//! can attach the file to an issue instead of describing the UI by hand.
//! The log lives under `$XDG_STATE_HOME/<channel>` (default
//! `~/.local/state/q-control`; the dev copy uses `q-dev`) and is plain text,
//! one event per line.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::runtime::EventKind;

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Turn file logging on. Called once by the GUI entry point; tests and
/// command-line modes never enable it, so they leave no files behind.
pub fn enable() {
    ENABLED.store(true, Ordering::Relaxed);
}

/// Where the event log is written. `None` only when no home directory exists.
pub fn log_path() -> Option<PathBuf> {
    let base = match std::env::var_os("XDG_STATE_HOME") {
        Some(value) if !value.is_empty() => PathBuf::from(value),
        _ => PathBuf::from(std::env::var_os("HOME")?).join(".local/state"),
    };
    Some(base.join(crate::channel().app_id()).join("events.log"))
}

/// Append one event line. Logging must never take the app down, so every
/// error is ignored.
pub fn append(at: std::time::Duration, kind: EventKind, text: &str) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let Some(path) = log_path() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(file, "{:>10.3}s {kind:?}: {text}", at.as_secs_f64());
    }
}
