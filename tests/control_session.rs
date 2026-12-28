//! Control-session integration tests with the fake control backend.

use q_control::detect::UsbMatch;
use q_control::input::Transport;
use q_control::lighting::Rgb;
use q_control::session::{ControlSession, StopOutcome, StopReason};
use q_control::usb::{
    mode_set_frame, FakeScimitar, ScimitarControl, SetBehavior, UsbError,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Shared(Arc<Mutex<FakeScimitar>>);

impl ScimitarControl for Shared {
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

fn device(transport: Transport) -> UsbMatch {
    UsbMatch {
        transport,
        sysfs_dir: "/sys/session-test".into(),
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
        control_hidraw: Some("/dev/hidraw-test".into()),
        side_hidraw: None,
    }
}

#[test]
fn wireless_pid_mismatch_refuses_before_any_mode_write() {
    let shared = Arc::new(Mutex::new(FakeScimitar::new(Transport::Wireless)));
    shared.lock().unwrap().paired_pid = 0xffff;
    let result = ControlSession::start(
        device(Transport::Wireless),
        Box::new(Shared(shared.clone())),
        Duration::ZERO,
        Duration::from_secs(30),
    );
    assert!(result.is_err());
    assert!(shared.lock().unwrap().writes.is_empty());
    assert_eq!(shared.lock().unwrap().mode, 1);
}

#[test]
fn timeout_restores_prior_mode_with_readback() {
    let shared = Arc::new(Mutex::new(FakeScimitar::new(Transport::Wired)));
    let mut session = ControlSession::start(
        device(Transport::Wired),
        Box::new(Shared(shared.clone())),
        Duration::ZERO,
        Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(shared.lock().unwrap().mode, 2);
    assert!(session.expired(Duration::from_secs(5)));
    assert_eq!(
        session.stop(Duration::from_secs(5), StopReason::Timeout),
        StopOutcome::Restored {
            prior_mode: 1,
            verified: true
        }
    );
    assert_eq!(shared.lock().unwrap().mode, 1);
    assert_eq!(
        session.mode_writes(),
        [
            mode_set_frame(Transport::Wired, 2),
            mode_set_frame(Transport::Wired, 1)
        ]
    );
}

#[test]
fn wireless_lighting_writes_only_volatile_resource_frames() {
    let shared = Arc::new(Mutex::new(FakeScimitar::new(Transport::Wireless)));
    let mut session = ControlSession::start(
        device(Transport::Wireless),
        Box::new(Shared(shared.clone())),
        Duration::ZERO,
        Duration::from_secs(30),
    )
    .unwrap();
    session
        .apply_lighting([Rgb::BABY_BLUE; 2], Duration::from_secs(1))
        .unwrap();
    let frames = shared.lock().unwrap().frames.clone();
    assert_eq!(frames.len(), 2, "open + write, no close while active: {frames:?}");
    assert_eq!(frames[0], vec![0x00, 0x09, 0x0d, 0x00, 0x01]);
    assert_eq!(&frames[1][..6], &[0x00, 0x09, 0x06, 0x00, 0x0c, 0x00]);
    assert_eq!(session.mode_writes(), [mode_set_frame(Transport::Wireless, 2)]);
    session.stop(Duration::from_secs(2), StopReason::User);
    assert_eq!(shared.lock().unwrap().mode, 1);
    let frames = shared.lock().unwrap().frames.clone();
    assert_eq!(frames.last().unwrap(), &vec![0x00, 0x09, 0x05, 0x01, 0x00]);
}

#[test]
fn failed_restore_is_reported_not_hidden() {
    let shared = Arc::new(Mutex::new(FakeScimitar::new(Transport::Wired)));
    let mut session = ControlSession::start(
        device(Transport::Wired),
        Box::new(Shared(shared.clone())),
        Duration::ZERO,
        Duration::from_secs(30),
    )
    .unwrap();
    shared
        .lock()
        .unwrap()
        .set_behaviors
        .push_back(SetBehavior::Fail);
    let outcome = session.stop(Duration::from_secs(1), StopReason::User);
    assert!(matches!(outcome, StopOutcome::Failed { .. }), "{outcome:?}");
}

#[test]
fn prior_mode_two_is_restored_too() {
    let shared = Arc::new(Mutex::new(FakeScimitar::with_mode(Transport::Wired, 2)));
    let mut session = ControlSession::start(
        device(Transport::Wired),
        Box::new(Shared(shared.clone())),
        Duration::ZERO,
        Duration::from_secs(30),
    )
    .unwrap();
    assert!(session.mode_writes().is_empty());
    assert_eq!(
        session.stop(Duration::from_secs(1), StopReason::Shutdown),
        StopOutcome::Restored {
            prior_mode: 2,
            verified: true
        }
    );
    assert_eq!(shared.lock().unwrap().mode, 2);
}
