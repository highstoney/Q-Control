use q_control::app::QControlApp;
use q_control::detect::detect;
use q_control::input::Transport;
use q_control::output::KeySink;
use q_control::profile::ProfileStore;
use q_control::runtime::{AppCore, RuntimeDeps};
use q_control::uinput::UinputKeyboard;
use q_control::usb::{HidrawControl, ReadStrategy, ScimitarControl};
use std::path::Path;
use std::time::Duration;

const APP_NAME: &str = "Q Control";
const SCAN_INTERVAL: Duration = Duration::from_secs(1);
const DEBOUNCE: Duration = Duration::from_millis(12);

fn main() -> std::process::ExitCode {
    q_control::set_channel(channel_from_args());
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}: {e}", q_control::channel().app_id());
            std::process::ExitCode::FAILURE
        }
    }
}

/// The dev copy is selected by running the `q-dev` launcher or passing
/// `--dev`; everything else is the stable app.
fn channel_from_args() -> q_control::Channel {
    let mut dev = false;
    for arg in std::env::args() {
        let stem = std::path::Path::new(&arg)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(|stem| stem == "q-dev")
            .unwrap_or(false);
        if stem || arg == "--dev" {
            dev = true;
            break;
        }
    }
    if dev {
        q_control::Channel::Dev
    } else {
        q_control::Channel::Stable
    }
}

fn run() -> Result<(), String> {
    let mut no_detect = false;
    let mut selftest = false;
    let mut detect_once = false;
    let mut probe = false;
    let mut legacy_ckb = false;
    let mut legacy_status = false;
    let mut legacy_selftest = false;
    let mut start_hidden = false;
    let mut read_strategy = ReadStrategy::InputReport;

    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--dev" => {}
            // The tray is always registered in GUI mode (closing the window
            // hides to it); --tray is accepted explicitly for the autostart
            // entry, and --start-hidden additionally launches hidden.
            "--tray" => {}
            "--start-hidden" => start_hidden = true,
            "--no-detect" => no_detect = true,
            "--selftest" => selftest = true,
            "--detect-once" => detect_once = true,
            "--probe" => probe = true,
            "--legacy-ckb" => legacy_ckb = true,
            "--legacy-ckb-status" => legacy_status = true,
            "--legacy-ckb-selftest" => legacy_selftest = true,
            "--help" | "-h" => {
                print_help();
                return Ok(());
            }
            "--version" | "-V" => {
                println!("{APP_NAME} {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            other if other.starts_with("--control-read=") => {
                let value = &other["--control-read=".len()..];
                read_strategy = ReadStrategy::parse(value).ok_or_else(|| {
                    format!("invalid --control-read value '{value}' (use input or feature)")
                })?;
            }
            other => {
                return Err(format!("unknown argument '{other}' (try --help)"));
            }
        }
    }

    if legacy_selftest {
        let n=q_control::legacy_ckb::selftest()?;
        println!("LEGACY VIRTUAL SELFTEST OK ({n} checks; synthetic only; no hardware)");return Ok(());
    }
    if legacy_status {
        let s=q_control::legacy_ckb::status();
        println!("Legacy Scimitar 1b1c:1b8b: physical {}, daemon nodes {}, dedicated FIFO {}, RGB advertised {}, DPI reported {}\n{}",s.physical,s.daemon_nodes,s.notify_ready,s.rgb_reported,s.dpi_reported,s.reason);return Ok(());
    }
    if legacy_ckb && q_control::channel()==q_control::Channel::Dev {return Err("Legacy adapter is available only in the stable app; never open a second reader".into());}
    if legacy_ckb && (probe || detect_once || no_detect) {return Err("--legacy-ckb is a separate opt-in mode; cannot combine with Bragi probe/detection flags".into());}
    if selftest {
        let checks = q_control::selftest::run()?;
        println!("SELFTEST OK ({checks} checks)");
        return Ok(());
    }

    if detect_once {
        // Read-only sysfs enumeration. Nothing under /dev is opened.
        let detection = detect(Path::new("/sys"));
        for line in &detection.raw {
            println!("{line}");
        }
        for note in &detection.notes {
            println!("note: {note}");
        }
        match &detection.selected {
            Some(device) => println!(
                "selected: {} {:04x}:{:04x}",
                device.transport.label(),
                device.vid,
                device.pid
            ),
            None => println!("selected: none"),
        }
        return Ok(());
    }

    if probe {
        // Read-only GET probe of the real control interface: it exercises the
        // same open + paired-child verification + mode read used by Start, but
        // never sends a SET and never touches lighting.
        let detection = detect(Path::new("/sys"));
        let device = detection
            .selected
            .ok_or_else(|| "no Scimitar detected".to_string())?;
        println!(
            "probe {} {} control hidraw {}",
            device.transport.label(),
            device.vid_pid(),
            device
                .control_hidraw
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "none".into())
        );
        let mut control =
            HidrawControl::open(&device, read_strategy).map_err(|e| e.to_string())?;
        let result = (|| -> Result<(), String> {
            if device.transport == Transport::Wireless {
                let pid = control
                    .get_paired_pid()
                    .map_err(|e| format!("paired child PID check failed: {e}"))?;
                println!("paired child PID: {pid:04x} (expected 1bdb)");
            }
            let mode = control
                .get_mode()
                .map_err(|e| format!("GET mode failed: {e}"))?;
            println!("mode: {mode}");
            Ok(())
        })();
        control.close();
        result?;
        println!("PROBE OK (GET only; no SET, no lighting)");
        return Ok(());
    }

    // One controller per desktop session: a second window would fight over
    // the control interface and the uinput keyboard. A normal launcher
    // launch while the app sits in the tray asks the running instance to
    // show its window over the scoped runtime socket (SIGUSR1 fallback)
    // and then exits without disturbing it.
    let instance = match single_instance()? {
        Some(file) => file,
        None => {
            if legacy_ckb {return Err("Quit the already running Q-Control before starting legacy mode".into());}
            q_control::ipc::request_show(q_control::channel().app_id())?;
            return Ok(());
        }
    };

    let deps = RuntimeDeps {
        detector: Box::new(move || if legacy_ckb { q_control::detect::Detection::default() } else { detect(Path::new("/sys")) }),
        control_factory: Box::new(move |device| {
            HidrawControl::open(device, read_strategy)
                .map(|control| Box::new(control) as Box<dyn ScimitarControl>)
        }),
        sink_factory: Box::new(|| {
            UinputKeyboard::open().map(|keyboard| Box::new(keyboard) as Box<dyn KeySink>)
        }),
        launcher: Box::new(|argv| {
            let (program, args) = argv.split_first().ok_or("empty launch command")?;
            std::process::Command::new(program)
                .args(args)
                .spawn()
                .map(|_child| ())
                .map_err(|e| format!("{program}: {e}"))
        }),
        profile_store: ProfileStore::new(ProfileStore::default_root()),
        session_max: Duration::MAX,
        scan_interval: SCAN_INTERVAL,
        debounce: DEBOUNCE,
        auto_session: true,
    };
    let mut core = AppCore::new(deps, !no_detect && !legacy_ckb);
    if legacy_ckb { core.attach_legacy(q_control::legacy_ckb::Reader::open()?)?; }

    q_control::signals::install()
        .map_err(|e| format!("could not install SIGTERM/SIGINT handlers: {e}"))?;

    q_control::eventlog::enable();

    // Tray actions and second-launch "show" requests share one channel into
    // the app. The tray itself is served on its own D-Bus thread.
    let app_id = q_control::channel().app_id();
    let (tray_tx, tray_rx) = std::sync::mpsc::channel();
    if let Err(e) = q_control::ipc::serve_show_requests(app_id, tray_tx.clone()) {
        eprintln!("warning: show-request socket unavailable: {e}");
    }
    let tray_shared = q_control::tray::TrayShared::new();
    let tray_config = q_control::tray::TrayServerConfig::production(
        q_control::channel().app_name(),
        "q-control",
        app_id,
    );
    let _tray_thread = q_control::tray::spawn_tray(
        tray_tx.clone(),
        tray_shared.clone(),
        tray_config,
    );
    let restart_request = q_control::tray::RestartRequest::new();
    let restart_executable = std::env::current_exe().map_err(|e| format!("cannot identify installed executable: {e}"))?;

    let options = eframe::NativeOptions {
        viewport: viewport()?.with_visible(!start_hidden),
        ..Default::default()
    };
    let tray_shared_app = tray_shared.clone();
    let restart_app = restart_request.clone();
    let result = eframe::run_native(
        q_control::channel().app_name(),
        options,
        Box::new(move |_cc| {
            let mut app = QControlApp::new(core, read_strategy);
            app.attach_tray(tray_rx, tray_shared_app, restart_app);
            app.set_start_hidden(start_hidden);
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| format!("could not start the desktop UI: {e}"));

    q_control::ipc::cleanup(app_id);
    result?;

    if restart_request.requested() {
        // Release the single-instance lock first, then re-exec the current
        // installed binary with the original arguments. The app has already
        // shut the session down cleanly (keys released, mode restored).
        drop(instance);
        restart_self(&restart_executable)?;
    }
    Ok(())
}

/// Re-exec the running executable with the original argv (after argv[0]).
/// Falls back to spawning a replacement if exec itself fails.
fn restart_self(executable: &std::path::Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let (exe, args) = q_control::tray::restart_argv(executable, &args);
    let err = std::process::Command::new(&exe).args(&args).exec();
    eprintln!("warning: exec to restart failed ({err}); spawning a replacement");
    std::process::Command::new(&exe)
        .args(&args)
        .spawn()
        .map(|_child| ())
        .map_err(|e| format!("could not restart {}: {e}", exe.display()))
}

/// Hold an exclusive lock for the lifetime of the GUI so a second launch
/// cannot compete for the mouse. Returns `None` when another instance holds it.
fn single_instance() -> Result<Option<std::fs::File>, String> {
    use std::fs::OpenOptions;
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let path = dir.join(format!("{}.lock", q_control::channel().app_id()));
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(_) => Ok(None),
    }
}

fn viewport() -> Result<eframe::egui::ViewportBuilder, String> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/q-control.png"))
        .map_err(|e| format!("could not decode the window icon: {e}"))?;
    Ok(eframe::egui::ViewportBuilder::default()
        .with_app_id(q_control::channel().app_id())
        .with_title(q_control::channel().app_name())
        .with_icon(icon)
        .with_inner_size([1320.0, 940.0])
        .with_min_inner_size([1040.0, 720.0]))
}

fn print_help() {
    println!(
        "{APP_NAME} - Linux side-button mapper

Usage: q-control [OPTIONS]   (run via the q-dev launcher or --dev for the dev copy)

Options:
  --tray                        Register the system-tray item (the default in GUI mode)
  --start-hidden                Start hidden in the tray (autostart; shown if the tray is unavailable)
  --no-detect                   Start with device detection disabled
  --detect-once                 Read-only sysfs enumeration and exit
  --probe                       GET-only control check (child PID, mode) and exit
  --legacy-ckb                  Experimental wired 1b8b notification adapter (explicit setup; see LEGACY-CKB.md)
  --legacy-ckb-status           Read-only exact 1b8b / ckb-next readiness
  --legacy-ckb-selftest         Simulate exact legacy mouse without hardware or output
  --control-read=input|feature  How to read control responses (default: input)
  --selftest                    Run the headless self-test with fake backends
  --version, -V                 Print the version
  --help, -h                    Print this help

Auto-connect starts the control session and key output when the mouse is
present; a manual Stop or Disable stays in effect until reconnect. Detection
is read-only sysfs; no device is opened before a device is selected.

The app needs narrow permissions for the Scimitar hidraw nodes (read/write for
the control interface, read for interface 2) and, only when key output is
enabled, /dev/uinput. It never installs permissions or runs as root. See README."
    );
}

#[test]
fn window_matches_the_desktop_entry() {
    let window = viewport().unwrap();
    assert_eq!(window.app_id.as_deref(), Some("q-control"));
    assert_eq!(window.title.as_deref(), Some("Q Control"));
    assert!(window.icon.is_some());
}
