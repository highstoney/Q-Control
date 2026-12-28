//! Scoped single-instance "show window" IPC.
//!
//! The primary instance listens on a Unix socket inside the per-session
//! runtime directory (`$XDG_RUNTIME_DIR/<app-id>.sock`, mode 0600). A second
//! launch (the normal desktop launcher while the app sits in the tray)
//! connects, writes `OPEN`, and exits; the primary then sees a
//! [`crate::tray::TrayAction::Open`]. If the socket cannot be reached, the
//! launcher reports failure instead of signalling an unverified pid.
//! Nothing here is reachable by other users or survives the login session.

use crate::tray::TrayAction;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::time::Duration;

pub fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(std::env::temp_dir)
}

pub fn socket_path(app_id: &str) -> PathBuf {
    runtime_dir().join(format!("{app_id}.sock"))
}

pub fn pid_path(app_id: &str) -> PathBuf {
    runtime_dir().join(format!("{app_id}.pid"))
}

/// Bind the show-request socket and serve it on a detached thread.
/// Returns `Err` only when another live instance already owns the socket.
pub fn serve_show_requests(
    app_id: &str,
    sender: std::sync::mpsc::Sender<TrayAction>,
) -> Result<(), String> {
    let path = socket_path(app_id);
    let listener = bind_listener(&path)?;
    write_pid_file(app_id);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let mut line = String::new();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut reader = BufReader::new(stream);
            let _ = reader.read_line(&mut line);
            if line.trim() == "OPEN" {
                let _ = sender.send(TrayAction::Open);
            }
        }
    });
    Ok(())
}

fn bind_listener(path: &PathBuf) -> Result<UnixListener, String> {
    match UnixListener::bind(path) {
        Ok(listener) => Ok(listener),
        Err(_) => {
            // Stale socket from a crashed instance, or a live one. Only a
            // successful connect proves a live primary exists.
            if UnixStream::connect(path).is_ok() {
                return Err("another instance is already serving".into());
            }
            let _ = std::fs::remove_file(path);
            UnixListener::bind(path).map_err(|e| format!("cannot bind {}: {e}", path.display()))
        }
    }
}

fn write_pid_file(app_id: &str) {
    let path = pid_path(app_id);
    if let Ok(mut file) = std::fs::File::create(&path) {
        let _ = writeln!(file, "{}", std::process::id());
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
}

/// Ask the running instance to show its window. Retries briefly because the
/// primary may still be between taking the single-instance lock and binding
/// this socket.
pub fn request_show(app_id: &str) -> Result<(), String> {
    let path = socket_path(app_id);
    let mut last_err = String::new();
    for _ in 0..30 {
        match UnixStream::connect(&path) {
            Ok(mut stream) => {
                stream
                    .set_write_timeout(Some(Duration::from_secs(2)))
                    .ok();
                if writeln!(stream, "OPEN").is_ok() {
                    return Ok(());
                }
                last_err = "could not write to the running instance".into();
            }
            Err(e) => last_err = e.to_string(),
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(format!(
        "another instance is running but could not be asked to open ({last_err})"
    ))
}

/// Remove the socket/pid files (best effort, on clean shutdown).
pub fn cleanup(app_id: &str) {
    let _ = std::fs::remove_file(socket_path(app_id));
    let _ = std::fs::remove_file(pid_path(app_id));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn show_request_reaches_the_server() {
        // Isolated runtime dir so the test never touches a real session.
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("XDG_RUNTIME_DIR", dir.path());
        let (tx, rx) = mpsc::channel();
        serve_show_requests("q-control-test-ipc", tx).expect("serve");
        request_show("q-control-test-ipc").expect("request");
        let action = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("action arrives");
        assert_eq!(action, TrayAction::Open);
        cleanup("q-control-test-ipc");
    }
}
