//! Headless self-test for the built binary (`scimitar --selftest`).
//!
//! Everything here uses fake backends. It never opens a real device, hidraw
//! node, `/dev/uinput` or the network. The integration test suite runs the real
//! binary entry point with this mode.

use crate::detect::{Detection, UsbMatch};
use crate::input::{word_from_controls, SideDecoder, SideEvent, Transport};
use crate::keymap::KeyChord;
use crate::output::{ChordEngine, FakeSink, KeySink, OutputError};
use crate::profile::Profile;
use crate::runtime::{AppCore, RuntimeDeps};
use crate::session::{ControlSession, HeartbeatOutcome, StopOutcome, StopReason};
use crate::usb::{
    classify_reply, mode_get_frame, mode_set_frame, parse_mode_response, parse_pid_response,
    property_get_frame, FakeScimitar, ReplyDisposition, ReplyKind, PROPERTY_PID,
    ScimitarControl, UsbError,
};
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
        sysfs_dir: format!("/sys/selftest-{transport:?}").into(),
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
        control_hidraw: None,
        side_hidraw: None,
    }
}

fn detection(device: Option<UsbMatch>) -> Detection {
    let mut d = Detection::default();
    match device.as_ref().map(|d| d.transport) {
        Some(Transport::Wired) => d.wired = device,
        Some(Transport::Wireless) => d.wireless = device,
        None => {}
    }
    d.selected = d.wired.clone().or_else(|| d.wireless.clone());
    d
}

fn report(transport: Transport, mask: u16) -> Vec<u8> {
    let word = word_from_controls(mask);
    let header = transport.expected_header();
    let mut bytes = vec![header[0], header[1]];
    bytes.extend_from_slice(&word.to_le_bytes());
    bytes.extend_from_slice(&[0, 0]);
    bytes
}

pub fn run() -> Result<usize, String> {
    let mut checks = 0usize;
    macro_rules! check {
        ($cond:expr, $what:expr) => {
            if !$cond {
                return Err(format!("selftest failed: {}", $what));
            }
            checks += 1;
        };
    }

    let ctrl_f13 = KeyChord::parse("Ctrl+Shift+F13").map_err(|e| e.to_string())?;
    check!(ctrl_f13.to_string() == "Ctrl+Shift+F13", "chord canonical form");
    check!(KeyChord::parse("Ctrl").is_err(), "modifier-only chord rejected");
    check!(
        KeyChord::parse("Ctrl+; rm -rf /").is_err(),
        "non-key text rejected"
    );

    check!(
        mode_get_frame(Transport::Wired) == vec![0x00, 0x08, 0x02, 0x03],
        "wired GET mode frame"
    );
    check!(
        property_get_frame(Transport::Wireless, PROPERTY_PID) == [0x00, 0x09, 0x02, 0x12],
        "wireless child GET property 0x12"
    );
    check!(
        mode_set_frame(Transport::Wireless, 2) == vec![0x00, 0x09, 0x01, 0x03, 0x00, 0x02, 0x00],
        "wireless SET mode frame"
    );
    let mut mode_response = vec![0u8; 64];
    mode_response[..5].copy_from_slice(&[0x00, 0x02, 0x00, 0x01, 0x00]);
    check!(
        parse_mode_response(&mode_response).ok() == Some(1),
        "mode response parse"
    );
    let mut pid_response = vec![0u8; 64];
    pid_response[..5].copy_from_slice(&[0x01, 0x02, 0x00, 0xdb, 0x1b]);
    check!(
        parse_pid_response(&pid_response).ok() == Some(0x1bdb),
        "paired PID response parse"
    );
    check!(parse_mode_response(&pid_response).is_err(), "PID is not a mode");
    mode_response[0] = 1;
    check!(parse_pid_response(&mode_response).is_err(), "stale mode is not a PID");
    check!(
        matches!(
            classify_reply(Transport::Wireless, ReplyKind::ChildPid, &mode_response),
            ReplyDisposition::Stale(_)
        ),
        "stale wireless mode reply is filtered from a child PID query"
    );
    mode_response[1] = 1;
    check!(parse_mode_response(&mode_response).is_err(), "SET ACK is not a GET");
    check!(
        matches!(
            classify_reply(Transport::Wireless, ReplyKind::ChildPid, &mode_response),
            ReplyDisposition::Stale(_)
        ),
        "SET ACK is filtered from a child PID query"
    );
    check!(
        classify_reply(Transport::Wireless, ReplyKind::Ack(1), &mode_response)
            == ReplyDisposition::Expected,
        "SET ACK is accepted only as an ACK"
    );
    check!(
        classify_reply(Transport::Wireless, ReplyKind::ChildPid, &pid_response)
            == ReplyDisposition::Expected,
        "exact child PID reply is accepted"
    );
    pid_response[3] = 0xdc;
    check!(
        matches!(
            classify_reply(Transport::Wireless, ReplyKind::ChildPid, &pid_response),
            ReplyDisposition::Mismatch(_)
        ),
        "wrong child PID is never accepted"
    );

    for transport in [Transport::Wired, Transport::Wireless] {
        let mut decoder = SideDecoder::new(transport, Duration::ZERO);
        for control in 0..crate::CONTROL_COUNT {
            let down = decoder.ingest(&report(transport, 1 << control), Duration::ZERO);
            check!(
                down == vec![SideEvent::Press(control as u8)],
                format!("{transport:?} control {} press", control + 1)
            );
            let up = decoder.ingest(&report(transport, 0), Duration::ZERO);
            check!(
                up == vec![SideEvent::Release(control as u8)],
                format!("{transport:?} control {} release", control + 1)
            );
        }
    }

    let mut wireless = SideDecoder::new(Transport::Wireless, Duration::ZERO);
    check!(
        wireless.ingest(&[0x01, 0x01, 0, 0, 0, 0], Duration::ZERO).is_empty(),
        "wireless 01 01 status ignored"
    );
    check!(
        wireless.ingest(&report(Transport::Wired, 1), Duration::ZERO).is_empty(),
        "wrong header dropped"
    );

    let mut debounced = SideDecoder::new(Transport::Wired, Duration::from_millis(10));
    check!(
        debounced.ingest(&report(Transport::Wired, 1), Duration::ZERO)
            == vec![SideEvent::Press(0)],
        "rapid press captured on the leading edge"
    );
    check!(
        debounced
            .ingest(&report(Transport::Wired, 0), Duration::from_millis(2))
            .is_empty(),
        "release is pending"
    );
    check!(
        debounced.tick(Duration::from_millis(11)).is_empty(),
        "release debounce not elapsed"
    );
    check!(
        debounced.tick(Duration::from_millis(12)) == vec![SideEvent::Release(0)],
        "release commits after debounce"
    );
    check!(
        debounced.disconnect().is_empty(),
        "disconnect after committed release is clean"
    );
    debounced.ingest(&report(Transport::Wired, 1), Duration::from_millis(20));
    check!(
        debounced.disconnect() == vec![SideEvent::Release(0)],
        "disconnect releases held button"
    );

    check!(
        crate::lighting::planar_payload([crate::lighting::Rgb::BABY_BLUE; 2])
            == [0x89, 0x89, 0x00, 0x00, 0xcf, 0xcf, 0x00, 0x00, 0xf0, 0xf0, 0x00, 0x00],
        "2-zone planar RGB payload"
    );
    check!(
        crate::lighting::write_payload([crate::lighting::Rgb::BABY_BLUE; 2])
            == vec![
                0x06, 0x00, 0x0c, 0x00, 0x00, 0x00, 0x89, 0x89, 0x00, 0x00, 0xcf, 0xcf, 0x00, 0x00,
                0xf0, 0xf0, 0x00, 0x00
            ],
        "verified lighting write payload"
    );
    check!(
        crate::lighting::frame(Transport::Wired, &crate::lighting::OPEN_PAYLOAD)
            == vec![0x00, 0x08, 0x0d, 0x00, 0x01],
        "wired lighting open frame"
    );
    check!(
        crate::lighting::frame(Transport::Wireless, &crate::lighting::CLOSE_PAYLOAD)
            == vec![0x00, 0x09, 0x05, 0x01, 0x00],
        "wireless lighting close frame"
    );

    let legacy: Profile = serde_json::from_str(
        r#"{"schema":1,"name":"legacy","bindings":[null,null,null,null,null,null,null,null,null,null,null,null]}"#,
    )
    .map_err(|e| e.to_string())?;
    check!(legacy.schema == crate::profile::SCHEMA_VERSION, "schema 1 profile migrates to current schema");
    check!(
        legacy.groups.len() == crate::profile::GROUP_COUNT,
        "migration gives three shortcut groups"
    );
    check!(
        legacy.group(0).bindings.len() == crate::profile::GROUP_BINDING_COUNT,
        "migration gives twelve side bindings"
    );
    check!(
        legacy.binding(crate::DPI_CONTROL).is_none(),
        "DPI unassigned after migration"
    );
    check!(
        legacy.lighting == crate::lighting::LightingRequest::default(),
        "migration gives default requested lighting"
    );

    let mut chords = ChordEngine::new(FakeSink::default());
    chords.set_enabled(true).map_err(|e| e.to_string())?;
    let f13 = KeyChord::parse("Ctrl+F13").map_err(|e| e.to_string())?;
    let f14 = KeyChord::parse("Ctrl+F14").map_err(|e| e.to_string())?;
    chords.press(0, &f13).map_err(|e| e.to_string())?;
    chords.press(1, &f14).map_err(|e| e.to_string())?;
    check!(chords.active_codes().len() == 3, "shared Ctrl pressed once");
    chords.release(0).map_err(|e| e.to_string())?;
    check!(
        chords.sink().pressed().contains(&29),
        "Ctrl still held by second chord"
    );
    chords.release(1).map_err(|e| e.to_string())?;
    check!(chords.active_codes().is_empty(), "all chord keys released");
    chords.set_enabled(false).map_err(|e| e.to_string())?;

    let mut session = ControlSession::start(
        device(Transport::Wired),
        Box::new(FakeScimitar::new(Transport::Wired)),
        Duration::ZERO,
        Duration::from_secs(5),
    )
    .map_err(|e| e.to_string())?;
    check!(session.prior_mode() == 1, "session records prior mode");
    let lighting_report = session
        .apply_lighting(
            [crate::lighting::Rgb::BABY_BLUE; 2],
            Duration::from_millis(500),
        )
        .map_err(|e| e.to_string())?;
    check!(
        lighting_report.zones == [crate::lighting::Rgb::BABY_BLUE; 2],
        "lighting report zones"
    );
    check!(
        session.lighting_frames().len() == 2
            && session.lighting_frames()[0] == vec![0x00, 0x08, 0x0d, 0x00, 0x01]
            && session.lighting_frames()[1][..6] == [0x00, 0x08, 0x06, 0x00, 0x0c, 0x00],
        "lighting open/write frames"
    );
    check!(session.lighting_handle_open(), "lighting handle kept open after apply");
    let outcome = session.stop(Duration::from_secs(1), StopReason::User);
    check!(
        session.lighting_frames().last() == Some(&vec![0x00, 0x08, 0x05, 0x01, 0x00]),
        "lighting close frame on stop"
    );
    check!(!session.lighting_handle_open(), "lighting handle closed on stop");
    check!(
        matches!(
            outcome,
            StopOutcome::Restored {
                prior_mode: 1,
                verified: true
            }
        ),
        "session restores and verifies mode 1"
    );
    check!(session.last_mode() == Some(1), "restore readback mode 1");
    check!(
        session.mode_writes()
            == [mode_set_frame(Transport::Wired, 2), mode_set_frame(Transport::Wired, 1)],
        "exactly two mode writes (set 2, restore 1)"
    );

    let mut timeout_session = ControlSession::start(
        device(Transport::Wired),
        Box::new(FakeScimitar::new(Transport::Wired)),
        Duration::ZERO,
        Duration::from_secs(1),
    )
    .map_err(|e| e.to_string())?;
    check!(timeout_session.expired(Duration::from_secs(1)), "session expiry");
    check!(
        matches!(
            timeout_session.stop(Duration::from_secs(1), StopReason::Timeout),
            StopOutcome::Restored { .. }
        ),
        "timeout restores mode"
    );

    let mut heartbeat_session = ControlSession::start(
        device(Transport::Wired),
        Box::new(FakeScimitar::new(Transport::Wired)),
        Duration::ZERO,
        Duration::from_secs(120),
    )
    .map_err(|e| e.to_string())?;
    check!(
        heartbeat_session.heartbeat(Duration::from_secs(11)).is_none(),
        "heartbeat is not due before 12 s"
    );
    check!(
        heartbeat_session.heartbeat(Duration::from_secs(12)) == Some(HeartbeatOutcome::Kept),
        "heartbeat keeps mode 2 at 12 s"
    );
    check!(heartbeat_session.mode_healthy(), "heartbeat reports healthy mode");
    heartbeat_session.stop(Duration::from_secs(13), StopReason::User);
    check!(
        heartbeat_session.heartbeat(Duration::from_secs(24)).is_none(),
        "no heartbeat after stop"
    );
    let lighting_summary = crate::session::LightingReport {
        zones: [crate::lighting::Rgb::BABY_BLUE; 2],
        open_status: vec![0x00, 0x0d, 0x00],
        write_status: vec![0x00, 0x06, 0x00],
    }
    .status_summary();
    check!(
        lighting_summary.contains("kept open") && !lighting_summary.contains("CLOSE acknowledged"),
        "lighting status does not claim a close"
    );

    let mut wrong = FakeScimitar::new(Transport::Wireless);
    wrong.paired_pid = 0x1234;
    let refused = ControlSession::start(
        device(Transport::Wireless),
        Box::new(wrong),
        Duration::ZERO,
        Duration::from_secs(5),
    );
    check!(
        refused
            .err()
            .map(|e| e.message.contains("paired child PID mismatch"))
            .unwrap_or(false),
        "wireless paired PID mismatch refused"
    );

    let mut profile = Profile::empty("selftest");
    profile.set_binding(0, Some(crate::action::Action::Key(ctrl_f13.clone())));
    profile.set_binding(
        crate::DPI_CONTROL,
        Some(crate::action::Action::Key(
            KeyChord::parse("F24").map_err(|e| e.to_string())?,
        )),
    );
    profile.group_mut(1).bindings[0] = Some(crate::action::Action::Key(
        KeyChord::parse("F14").map_err(|e| e.to_string())?,
    ));
    profile.lighting.logo = crate::lighting::Rgb::new(1, 2, 3);
    profile.lighting.side = crate::lighting::Rgb::new(4, 5, 6);
    profile.cycle_control = Some(crate::DPI_CONTROL);
    let json = serde_json::to_string(&profile).map_err(|e| e.to_string())?;
    let back: Profile = serde_json::from_str(&json).map_err(|e| e.to_string())?;
    check!(back == profile, "profile JSON roundtrip");
    check!(
        back.binding(crate::DPI_CONTROL)
            == Some(crate::action::Action::Key(
                KeyChord::parse("F24").map_err(|e| e.to_string())?
            )),
        "DPI binding is independent of the groups"
    );
    let mut switched = back.clone();
    check!(switched.set_active_group(1), "switch to group 2");
    check!(
        switched.binding(0)
            == Some(crate::action::Action::Key(
                KeyChord::parse("F14").map_err(|e| e.to_string())?
            )),
        "group 2 has its own B1 mapping"
    );
    check!(
        switched.binding(crate::DPI_CONTROL) == back.binding(crate::DPI_CONTROL),
        "group switch preserves the DPI binding"
    );
    check!(
        switched.cycle_group() == 2 && switched.cycle_group() == 0,
        "group cycle wraps through all three groups"
    );
    check!(
        crate::action::Action::parse("MediaPlayPause").ok()
            == Some(crate::action::Action::Key(
                KeyChord::parse("MediaPlayPause").map_err(|e| e.to_string())?
            )),
        "media key action parses"
    );
    check!(
        crate::action::Action::parse("Group:Next").ok()
            == Some(crate::action::Action::Group(crate::action::GroupAction::Next)),
        "group action parses"
    );
    check!(
        crate::action::Action::parse("Layer:Hold 1").ok()
            == Some(crate::action::Action::Layer(crate::action::LayerAction::Hold(0))),
        "layer hold action parses"
    );
    check!(
        crate::action::Action::parse("Shell:rm").is_err(),
        "unknown action is rejected"
    );
    let mut layered = Profile::empty("layers");
    layered.set_layer_binding(0, 0, Some(crate::action::Action::Key(ctrl_f13.clone())));
    check!(
        layered.layer_binding(0, 0) == Some(crate::action::Action::Key(ctrl_f13.clone())),
        "layer binding stored separately from the group"
    );

    // Full runtime flow with fakes: press B1, then hotplug loss must release the
    // keys and restore the control mode.
    let detection_state = Arc::new(Mutex::new(detection(Some(device(Transport::Wired)))));
    let control = Arc::new(Mutex::new(FakeScimitar::new(Transport::Wired)));
    let sink = Arc::new(Mutex::new(FakeSink::default()));
    let profile_dir = std::env::temp_dir().join(format!(
        "scimitar-selftest-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let deps = RuntimeDeps {
        detector: {
            let detection_state = detection_state.clone();
            Box::new(move || detection_state.lock().unwrap().clone())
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
        profile_store: crate::profile::ProfileStore::new(profile_dir.join("profiles")),
        session_max: Duration::from_secs(30),
        scan_interval: Duration::from_secs(1),
        debounce: Duration::ZERO,
        auto_session: false,
    };
    let mut core = AppCore::new(deps, true);
    core.tick(Duration::ZERO);
    core.set_action(0, Some(crate::action::Action::Key(ctrl_f13)));
    core.start_session().map_err(|e| e)?;
    core.set_output_enabled(true).map_err(|e| e)?;
    core.ingest_report(&report(Transport::Wired, 1), Duration::from_millis(1));
    check!(
        !sink.lock().unwrap().pressed().is_empty(),
        "runtime pressed chord through fake sink"
    );
    *detection_state.lock().unwrap() = detection(None);
    core.tick(Duration::from_secs(1));
    let pressed = sink.lock().unwrap().pressed();
    let mode = control.lock().unwrap().mode;
    check!(pressed.is_empty(), "hotplug released every key");
    check!(mode == 1, "hotplug restored hardware mode");
    check!(!core.output_enabled(), "hotplug disabled key output");
    let _ = std::fs::remove_dir_all(&profile_dir);

    Ok(checks)
}
