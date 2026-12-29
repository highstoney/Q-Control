//! End-to-end core flows with fake backends: all twelve buttons on both
//! transports, chord ref-counting, release on disconnect, toggle, hotplug and
//! debounce. No real device or `/dev/uinput` is touched.

use q_control::action::Action;
use q_control::detect::{Detection, UsbMatch};
use q_control::input::{word_from_controls, Transport};
use q_control::keymap::{Key, KeyChord};
use q_control::output::{FakeSink, KeySink, OutputError, SinkEvent};
use q_control::profile::ProfileStore;
use q_control::runtime::{AppCore, RuntimeDeps};
use q_control::usb::{FakeScimitar, ScimitarControl, UsbError};
use q_control::DPI_CONTROL;
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct SharedControl(Arc<Mutex<FakeScimitar>>);

impl ScimitarControl for SharedControl {
    fn transport(&self) -> Transport {
        self.0.lock().unwrap().transport
    }
    fn get_mode(&mut self) -> Result<u8, UsbError> {
        self.0.lock().unwrap().get_mode()
    }
    fn set_mode(&mut self, mode: u8) -> Result<(), UsbError> {
        self.0.lock().unwrap().set_mode(mode)
    }
    fn get_paired_pid(&mut self) -> Result<u16, UsbError> {
        self.0.lock().unwrap().get_paired_pid()
    }
    fn request(&mut self, payload: &[u8], response_len: usize) -> Result<Vec<u8>, UsbError> {
        self.0.lock().unwrap().request(payload, response_len)
    }
    fn close(&mut self) {
        self.0.lock().unwrap().close();
    }
}

struct SharedSink(Arc<Mutex<FakeSink>>);

impl KeySink for SharedSink {
    fn press(&mut self, keycode: u16) -> Result<(), OutputError> {
        self.0.lock().unwrap().press(keycode)
    }
    fn release(&mut self, keycode: u16) -> Result<(), OutputError> {
        self.0.lock().unwrap().release(keycode)
    }
}

fn device(transport: Transport) -> UsbMatch {
    UsbMatch {
        transport,
        sysfs_dir: format!("/sys/flow-{transport:?}").into(),
        vid: 0x1b1c,
        pid: match transport {
            Transport::Wired => 0x1bdb,
            Transport::Wireless => 0x1bdc,
        },
        manufacturer: None,
        product: None,
        serial: None,
        bus: 1,
        devnum: 2,
        control_interface: 1,
        protocol_target: transport.protocol_target(),
        control_usb_endpoints: vec![0x04, 0x84],
        control_hidraw: Some("/dev/hidraw-control-test".into()),
        side_hidraw: None,
    }
}

fn detection(transport: Option<Transport>) -> Detection {
    let mut d = Detection::default();
    match transport {
        Some(Transport::Wired) => d.wired = Some(device(Transport::Wired)),
        Some(Transport::Wireless) => d.wireless = Some(device(Transport::Wireless)),
        None => {}
    }
    d.selected = d.wired.clone().or_else(|| d.wireless.clone());
    d
}

struct Harness {
    core: AppCore,
    detection: Arc<Mutex<Detection>>,
    control: Arc<Mutex<FakeScimitar>>,
    sink: Arc<Mutex<FakeSink>>,
    _dir: tempfile::TempDir,
}

fn harness(transport: Option<Transport>, debounce: Duration) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let detection = Arc::new(Mutex::new(detection(transport)));
    let control = Arc::new(Mutex::new(FakeScimitar::new(
        transport.unwrap_or(Transport::Wired),
    )));
    let sink = Arc::new(Mutex::new(FakeSink::default()));
    let deps = RuntimeDeps {
        detector: {
            let detection = detection.clone();
            Box::new(move || detection.lock().unwrap().clone())
        },
        control_factory: {
            let control = control.clone();
            Box::new(move |_| Ok(Box::new(SharedControl(control.clone())) as Box<dyn ScimitarControl>))
        },
        sink_factory: {
            let sink = sink.clone();
            Box::new(move || Ok(Box::new(SharedSink(sink.clone())) as Box<dyn KeySink>))
        },
        launcher: Box::new(|_| Ok(())),
        profile_store: ProfileStore::new(dir.path().join("profiles")),
        session_max: Duration::from_secs(30),
        scan_interval: Duration::from_secs(1),
        debounce,
        auto_session: false,
    };
    let mut core = AppCore::new(deps, true);
    core.tick(Duration::ZERO);
    Harness {
        core,
        detection,
        control,
        sink,
        _dir: dir,
    }
}

fn report(transport: Transport, mask: u16) -> Vec<u8> {
    let word = (mask as u32) << 5;
    let header = transport.expected_header();
    let mut bytes = vec![header[0], header[1]];
    bytes.extend_from_slice(&word.to_le_bytes());
    bytes.extend_from_slice(&[0, 0]);
    bytes
}

fn press(core: &mut AppCore, button: u8, now: Duration) {
    let transport = core.selected().unwrap().transport;
    core.ingest_report(&report(transport, 1 << button), now);
}

fn release_all_buttons(core: &mut AppCore, now: Duration) {
    let transport = core.selected().unwrap().transport;
    core.ingest_report(&report(transport, 0), now);
}

#[test]
fn all_twelve_buttons_on_both_transports() {
    for transport in [Transport::Wired, Transport::Wireless] {
        let mut h = harness(Some(transport), Duration::ZERO);
        for button in 0..12 {
            h.core.set_action(
                button,
                Some(Action::Key(
                    KeyChord::parse(&format!("F{}", 13 + button)).unwrap(),
                )),
            );
        }
        h.core.set_output_enabled(true).unwrap();
        for button in 0..12u8 {
            press(&mut h.core, button, Duration::from_millis(1));
            release_all_buttons(&mut h.core, Duration::from_millis(2));
        }
        let sink = h.sink.lock().unwrap();
        assert_eq!(sink.events.len(), 24, "{transport:?}");
        assert!(sink.pressed().is_empty(), "{transport:?}");
        assert_eq!(h.control.lock().unwrap().mode, 1, "no session started");
    }
}

#[test]
fn shared_modifier_is_refcounted_and_released_on_hotplug() {
    let mut h = harness(Some(Transport::Wired), Duration::ZERO);
    h.core
        .set_action(0, Some(Action::Key(KeyChord::parse("Ctrl+F13").unwrap())));
    h.core
        .set_action(1, Some(Action::Key(KeyChord::parse("Ctrl+F14").unwrap())));
    h.core.start_session().unwrap();
    h.core.set_output_enabled(true).unwrap();
    assert_eq!(h.control.lock().unwrap().mode, 2);

    press(&mut h.core, 0, Duration::from_millis(1));
    // Reports are full state snapshots: hold B1 while pressing B2.
    let transport = h.core.selected().unwrap().transport;
    h.core
        .ingest_report(&report(transport, 0b11), Duration::from_millis(2));
    let (ctrl_presses, events) = {
        let sink = h.sink.lock().unwrap();
        (
            sink.events
                .iter()
                .filter(|e| **e == SinkEvent::Press(Key::LeftCtrl.keycode()))
                .count(),
            sink.events.clone(),
        )
    };
    assert_eq!(ctrl_presses, 1, "Ctrl must be pressed only once; events: {events:?}");

    *h.detection.lock().unwrap() = detection(None);
    h.core.tick(Duration::from_secs(1));

    assert!(h.sink.lock().unwrap().pressed().is_empty());
    assert_eq!(h.control.lock().unwrap().mode, 1, "prior mode restored");
    assert!(!h.core.output_enabled());
    assert!(!h.core.session_active());
}

#[test]
fn output_toggle_starts_disabled_and_debounce_gates_presses() {
    let mut h = harness(Some(Transport::Wired), Duration::from_millis(20));
    h.core.set_action(0, Some(Action::Key(KeyChord::parse("F13").unwrap())));
    press(&mut h.core, 0, Duration::from_millis(100));
    h.core.tick(Duration::from_millis(130));
    assert!(h.sink.lock().unwrap().events.is_empty(), "output was disabled");

    // Release B1 (and let the debounce commit) before pressing it again.
    let transport = h.core.selected().unwrap().transport;
    h.core
        .ingest_report(&report(transport, 0), Duration::from_millis(140));
    h.core.tick(Duration::from_millis(160));

    h.core.set_output_enabled(true).unwrap();
    // Press is never lost, even for a rapid tap.
    press(&mut h.core, 0, Duration::from_millis(200));
    assert_eq!(
        h.sink.lock().unwrap().events,
        vec![SinkEvent::Press(Key::F13.keycode())]
    );
    let transport = h.core.selected().unwrap().transport;
    h.core
        .ingest_report(&report(transport, 0), Duration::from_millis(205));
    h.core.tick(Duration::from_millis(210));
    assert_eq!(h.sink.lock().unwrap().events.len(), 1, "release pending");
    h.core.tick(Duration::from_millis(226));
    assert_eq!(
        h.sink.lock().unwrap().events,
        vec![
            SinkEvent::Press(Key::F13.keycode()),
            SinkEvent::Release(Key::F13.keycode())
        ]
    );

    h.core.set_output_enabled(false).unwrap();
    assert!(h.sink.lock().unwrap().pressed().is_empty());
}

#[test]
fn hotplug_reconnect_never_autostarts_a_session() {
    let mut h = harness(Some(Transport::Wired), Duration::ZERO);
    *h.detection.lock().unwrap() = detection(None);
    h.core.tick(Duration::from_secs(1));
    assert!(h.core.selected().is_none());
    assert!(!h.core.session_active());

    *h.detection.lock().unwrap() = detection(Some(Transport::Wireless));
    h.core.tick(Duration::from_secs(2));
    assert_eq!(
        h.core.selected().unwrap().transport,
        Transport::Wireless
    );
    assert!(!h.core.session_active(), "session must be explicit");
    assert!(!h.core.output_enabled());
}

#[test]
fn reconnect_after_session_loss_allows_a_new_session() {
    let mut h = harness(Some(Transport::Wired), Duration::ZERO);
    h.core
        .set_action(0, Some(Action::Key(KeyChord::parse("F13").unwrap())));
    h.core.start_session().unwrap();
    h.core.set_output_enabled(true).unwrap();
    press(&mut h.core, 0, Duration::from_millis(1));
    assert!(!h.sink.lock().unwrap().pressed().is_empty());

    // The wired mouse disappears and the receiver takes over.
    *h.detection.lock().unwrap() = detection(Some(Transport::Wireless));
    h.control.lock().unwrap().transport = Transport::Wireless;
    h.core.tick(Duration::from_secs(1));

    assert!(!h.core.session_active(), "session stops on reconnect");
    assert!(h.sink.lock().unwrap().pressed().is_empty(), "held keys released");
    assert!(!h.core.output_enabled(), "output disabled on reconnect");
    assert_eq!(h.control.lock().unwrap().mode, 1, "mode restored");

    // The new transport can start a fresh session; nothing stayed wedged.
    h.core.start_session().unwrap();
    assert!(h.core.session_active());
    h.core.stop_session().unwrap();
    assert!(!h.core.session_active());
}

#[test]
fn dead_control_interface_during_hotplug_does_not_wedge_the_app() {
    let mut h = harness(Some(Transport::Wireless), Duration::ZERO);
    h.core.start_session().unwrap();
    {
        let mut control = h.control.lock().unwrap();
        control.pid_failure = true;
        control.get_mode_failures = 100;
    }
    *h.detection.lock().unwrap() = detection(None);
    h.core.tick(Duration::from_secs(1));
    assert!(!h.core.session_active());
    assert!(!h.core.output_enabled());

    // Reconnect with a healthy control backend.
    {
        let mut control = h.control.lock().unwrap();
        control.pid_failure = false;
        control.get_mode_failures = 0;
    }
    *h.detection.lock().unwrap() = detection(Some(Transport::Wireless));
    h.core.tick(Duration::from_secs(2));
    h.core.start_session().unwrap();
    assert!(h.core.session_active());
    h.core.stop_session().unwrap();
}

#[test]
fn dpi_control_press_release_on_both_transports() {
    for transport in [Transport::Wired, Transport::Wireless] {
        let mut h = harness(Some(transport), Duration::ZERO);
        h.core
            .set_action(DPI_CONTROL, Some(Action::Key(KeyChord::parse("F13").unwrap())));
        h.core.set_output_enabled(true).unwrap();
        let header = transport.expected_header();
        let word = word_from_controls(1 << DPI_CONTROL);
        let mut report = vec![header[0], header[1]];
        report.extend_from_slice(&word.to_le_bytes());
        report.extend_from_slice(&[0, 0]);
        h.core.ingest_report(&report, Duration::from_millis(1));
        assert!(h.core.held()[DPI_CONTROL], "{transport:?}");
        h.core.tick(Duration::from_millis(450));
        assert!(h.sink.lock().unwrap().events.is_empty());

        let mut release = vec![header[0], header[1]];
        release.extend_from_slice(&0u32.to_le_bytes());
        release.extend_from_slice(&[0, 0]);
        h.core.ingest_report(&release, Duration::from_millis(460));
        assert!(!h.core.held()[DPI_CONTROL], "{transport:?}");
        h.core.tick(Duration::from_millis(861));
        assert!(h.core.group_select_active(Duration::from_millis(861)));
        assert!(h.sink.lock().unwrap().events.is_empty());
        assert!(h.sink.lock().unwrap().pressed().is_empty(), "{transport:?}");
    }
}

#[test]
fn disabled_output_logs_preview_without_events() {
    let mut h = harness(Some(Transport::Wireless), Duration::ZERO);
    h.core.set_action(0, Some(Action::Key(KeyChord::parse("Ctrl+Shift+F13").unwrap())));
    press(&mut h.core, 0, Duration::from_millis(1));
    assert!(h.sink.lock().unwrap().events.is_empty());
    assert!(h
        .core
        .events()
        .any(|e| e.text.contains("preview only")));
}
