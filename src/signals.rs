//! SIGTERM/SIGINT handling for graceful mode restore.
//!
//! The handler only sets an atomic flag (async-signal-safe). The UI loop notices
//! it, stops the control session (restoring the prior mode), releases keys and
//! closes the window.

use std::sync::atomic::{AtomicBool, Ordering};

static SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// Set by SIGUSR1 (the single-instance fallback: a second launch asks the
/// running instance to show its window).
static SHOW: AtomicBool = AtomicBool::new(false);

extern "C" fn handler(signal: libc::c_int) {
    if signal == libc::SIGUSR1 {
        SHOW.store(true, Ordering::SeqCst);
    } else {
        SHUTDOWN.store(true, Ordering::SeqCst);
    }
}

pub fn install() -> std::io::Result<()> {
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handler as *const () as libc::sighandler_t;
        action.sa_flags = 0;
        libc::sigemptyset(&mut action.sa_mask);
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGUSR1] {
            if libc::sigaction(signal, &action, std::ptr::null_mut()) != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

pub fn requested() -> bool {
    SHUTDOWN.load(Ordering::SeqCst)
}

pub fn show_requested() -> bool {
    SHOW.load(Ordering::SeqCst)
}

pub fn clear_show() {
    SHOW.store(false, Ordering::SeqCst);
}

/// Test helper.
pub fn clear() {
    SHUTDOWN.store(false, Ordering::SeqCst);
    SHOW.store(false, Ordering::SeqCst);
}

/// Test helper: simulate the flag the signal handler would set.
pub fn request_for_test() {
    SHUTDOWN.store(true, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_helpers_roundtrip() {
        clear();
        assert!(!requested());
        request_for_test();
        assert!(requested());
        clear();
        assert!(!requested());
    }
}
