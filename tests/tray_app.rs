//! App-level tray lifecycle tests: close-to-tray vs quit, tray actions,
//! restart request, and the local update dialog (missing source and a fake
//! runner end-to-end). Everything runs against fake backends in temp dirs;
//! no device, bus, or installed binary is touched.

use q_control::app::QControlApp;
use q_control::detect::Detection;
use q_control::profile::ProfileStore;
use q_control::runtime::{AppCore, RuntimeDeps};
use q_control::tray::{CloseDecision, RestartRequest, TrayAction, TrayServerConfig, TrayShared};
use q_control::update::{self, CommandRunner};
use q_control::usb::ReadStrategy;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

fn core(dir: &Path) -> AppCore {
    let deps = RuntimeDeps {
        detector: Box::new(Detection::default),
        control_factory: Box::new(|_| panic!("test must never open a control backend")),
        sink_factory: Box::new(|| panic!("test must never open a key sink")),
        launcher: Box::new(|_| Ok(())),
        profile_store: ProfileStore::new(dir.join("profiles")),
        session_max: Duration::from_secs(30),
        scan_interval: Duration::from_secs(1),
        debounce: Duration::from_millis(5),
        auto_session: false,
    };
    AppCore::new(deps, false)
}

struct Fixture {
    app: QControlApp,
    rx_keep: Option<mpsc::Sender<TrayAction>>,
    shared: TrayShared,
    restart: RestartRequest,
    _dir: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let mut app = QControlApp::new(core(dir.path()), ReadStrategy::InputReport);
    let (tx, rx) = mpsc::channel();
    let shared = TrayShared::new();
    let restart = RestartRequest::new();
    app.attach_tray(rx, shared.clone(), restart.clone());
    Fixture {
        app,
        rx_keep: Some(tx),
        shared,
        restart,
        _dir: dir,
    }
}

#[test]
fn close_hides_only_when_tray_registered() {
    let mut f = fixture();
    // No registration yet: close must quit cleanly, never strand a window.
    assert_eq!(f.app.on_close_requested(), CloseDecision::Quit);
    assert!(f.app.core().shutdown_requested());
    assert!(!f.app.window_hidden());

    let mut f = fixture();
    f.shared.force_registered();
    assert_eq!(f.app.on_close_requested(), CloseDecision::HideToTray);
    assert!(f.app.window_hidden());
    assert!(!f.app.core().shutdown_requested(), "hide must keep running");
}

#[test]
fn tray_open_via_channel_shows_the_window() {
    let mut f = fixture();
    f.shared.force_registered();
    assert_eq!(f.app.on_close_requested(), CloseDecision::HideToTray);
    assert!(f.app.window_hidden());
    f.rx_keep
        .as_ref()
        .unwrap()
        .send(TrayAction::Open)
        .unwrap();
    f.app.poll_background_tasks();
    assert!(!f.app.window_hidden(), "Open must unhide the window");
    assert!(!f.app.core().shutdown_requested());
}

#[test]
fn tray_quit_and_restart_use_the_clean_shutdown_path() {
    let mut f = fixture();
    f.app.handle_tray_action(TrayAction::Quit);
    assert!(f.app.core().shutdown_requested());
    assert!(!f.restart.requested(), "plain quit must not restart");

    let mut f = fixture();
    f.app.handle_tray_action(TrayAction::Restart);
    assert!(f.app.core().shutdown_requested());
    assert!(f.restart.requested(), "restart must be flagged for main()");
    assert!(f.app.restart_requested());
}

#[test]
fn update_without_configured_source_is_actionable_not_fake() {
    let mut f = fixture();
    let missing_cfg = f._dir.path().join("nope/update.json");
    let installed = f._dir.path().join("bin/q-control");
    f.app.set_update_paths(missing_cfg.clone(), installed);
    f.app.handle_tray_action(TrayAction::Update);
    assert!(f.app.update_dialog_open());
    assert_eq!(f.app.update_dialog_source(), None);
    let err = f.app.update_dialog_error().expect("error shown");
    assert!(err.contains("install.sh"), "{err}");
    assert!(err.contains("update.json"), "{err}");
    assert!(!f.app.update_running());
}

struct FakeRunner {
    build_ok: bool,
    built_path: PathBuf,
    calls: Arc<Mutex<Vec<String>>>,
}

impl CommandRunner for FakeRunner {
    fn run(
        &self,
        program: &str,
        args: &[OsString],
        _cwd: Option<&Path>,
    ) -> Result<Output, String> {
        self.calls
            .lock()
            .unwrap()
            .push(format!(
                "{program} {}",
                args.join(std::ffi::OsStr::new(" ")).to_string_lossy()
            ));
        let ok = if program == "cargo" {
            if self.build_ok {
                if let Some(parent) = self.built_path.parent() {
                    std::fs::create_dir_all(parent).unwrap();
                }
                std::fs::write(&self.built_path, b"new-binary").unwrap();
            }
            self.build_ok
        } else {
            true
        };
        #[cfg(unix)]
        let status = {
            use std::os::unix::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(if ok { 0 } else { 1 << 8 })
        };
        #[cfg(not(unix))]
        let status = if ok {
            std::process::ExitStatus::SUCCESS
        } else {
            panic!("unix-only test helper")
        };
        Ok(Output {
            status,
            stdout: Vec::new(),
            stderr: if ok { Vec::new() } else { b"fake failure".to_vec() },
        })
    }
}

fn project_fixture(build_ok: bool) -> (Fixture, PathBuf, PathBuf, Arc<Mutex<Vec<String>>>) {
    let mut f = fixture();
    let root = f._dir.path().to_path_buf();
    let source = root.join("project");
    std::fs::create_dir_all(source.join("src")).unwrap();
    std::fs::write(source.join("Cargo.toml"), "[package]\n").unwrap();
    std::fs::write(source.join("src/main.rs"), "fn main() {}\n").unwrap();
    let bin_dir = root.join("installed");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let installed = bin_dir.join("q-control");
    std::fs::write(&installed, b"old-binary").unwrap();
    let cfg = root.join("update.json");
    update::save_source_dir(&cfg, &source).unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let runner = FakeRunner {
        build_ok,
        built_path: source.join("target/release/q-control"),
        calls: calls.clone(),
    };
    f.app.set_update_paths(cfg, installed.clone());
    f.app.set_update_runner(Arc::new(runner));
    (f, source, installed, calls)
}

fn run_dialog_update(f: &mut Fixture) {
    f.app.handle_tray_action(TrayAction::Update);
    assert!(f.app.update_dialog_open());
    assert!(f.app.update_dialog_error().is_none());
    f.app.confirm_update();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while f.app.update_running() && std::time::Instant::now() < deadline {
        f.app.poll_background_tasks();
        std::thread::sleep(Duration::from_millis(10));
    }
    f.app.poll_background_tasks();
    assert!(!f.app.update_running());
}

#[test]
fn update_success_replaces_installed_binary_via_dialog() {
    let (mut f, source, installed, calls) = project_fixture(true);
    run_dialog_update(&mut f);
    assert_eq!(std::fs::read(&installed).unwrap(), b"new-binary");
    let backup = installed.parent().unwrap().join("q-control.bak");
    assert_eq!(std::fs::read(&backup).unwrap(), b"old-binary");
    let calls = calls.lock().unwrap();
    assert!(calls.iter().any(|c| c.contains("--offline")), "{calls:?}");
    assert!(calls.iter().any(|c| c.contains("--selftest")), "{calls:?}");
    let _ = source;
}

#[test]
fn update_build_failure_leaves_installed_binary_untouched() {
    let (mut f, _source, installed, _calls) = project_fixture(false);
    run_dialog_update(&mut f);
    assert_eq!(std::fs::read(&installed).unwrap(), b"old-binary");
    let backup = installed.parent().unwrap().join("q-control.bak");
    assert!(!backup.exists(), "no backup/replace on build failure");
}

#[test]
fn production_tray_config_names_the_item() {
    let cfg = TrayServerConfig::production("Q Control", "q-control", "q-control");
    assert!(cfg
        .service_name
        .starts_with("org.kde.StatusNotifierItem-"));
    assert!(cfg.register_with_watcher);
}

#[test]
fn second_launch_asks_the_running_instance_to_open() {
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::UnixListener;

    // Isolated runtime dir: a fake primary holds the single-instance lock
    // and listens on the show socket; the real binary is the second launch.
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().to_path_buf();
    let _lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .open(runtime.join("q-control.lock"))
        .unwrap();
    _lock.try_lock().expect("test holds the instance lock");
    let listener = UnixListener::bind(runtime.join("q-control.sock")).unwrap();
    let (line_tx, line_rx) = mpsc::channel();
    std::thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            let mut line = String::new();
            let _ = BufReader::new(stream).read_line(&mut line);
            let _ = line_tx.send(line);
        }
    });

    let status = std::process::Command::new(env!("CARGO_BIN_EXE_q-control"))
        .arg("--tray")
        .env("XDG_RUNTIME_DIR", &runtime)
        .status()
        .expect("run second instance");
    assert!(status.success(), "second launch should exit cleanly");
    let line = line_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("primary received the show request");
    assert_eq!(line.trim(), "OPEN");
}

#[test]
fn help_lists_the_tray_flags() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_q-control"))
        .arg("--help")
        .output()
        .expect("run --help");
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("--tray"), "{text}");
    assert!(text.contains("--start-hidden"), "{text}");
}
