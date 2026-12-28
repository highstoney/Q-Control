//! Scimitar control protocol and the hidraw control backend.
//!
//! Verified protocol facts (from hardware evidence supplied with the task):
//! - wired (1b1c:1bdb) control interface 1, Bragi target byte 0x08
//!   (payload address, not a USB endpoint):
//!   GET mode frame `00 08 02 03`, SET mode frame `00 08 01 03 00 02 00`;
//! - wireless (1b1c:1bdc receiver) control interface 1, Bragi target byte 0x09:
//!   SET mode frame `00 09 01 03 00 02 00`;
//! - mode response is 64 bytes and the mode is byte 3
//!   (`00 02 00 01 ...` wired, `01 02 00 01 ...` wireless);
//! - wireless property 0x12 response identifies the paired child PID at bytes
//!   3..5 little-endian (`01 02 00 db 1b ...` = 0x1bdb);
//! - mode 1 is the original/hardware mode, mode 2 is the software mode used
//!   while the control session is active.
//!
//! This backend writes the 65-byte padded output report to the control
//! interface's hidraw node and reads the 64-byte response either as an input
//! report or as a HID feature report (explicitly selectable). It never claims a
//! USB interface, detaches a kernel driver or performs a key-assignment write.

use crate::detect::UsbMatch;
use crate::input::Transport;
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::raw::{c_int, c_ulong};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const CORSAIR_VID: u16 = 0x1b1c;
pub const SCIMITAR_PID: u16 = 0x1bdb;
pub const SLIPSTREAM_PID: u16 = 0x1bdc;
pub const PAIRED_CHILD_PID: u16 = SCIMITAR_PID;
pub const MODE_HARDWARE: u8 = 1;
pub const MODE_SOFTWARE: u8 = 2;
pub const PROPERTY_PID: u8 = 0x12;

const CMD_GET: u8 = 0x02;
const CMD_SET: u8 = 0x01;
const REG_MODE: u8 = 0x03;
const OUT_REPORT_LEN: usize = 65;
const IN_REPORT_LEN: usize = 64;
const CONTROL_TIMEOUT: Duration = Duration::from_millis(750);
const MAX_REPORTS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadStrategy {
    /// Read the response as a hidraw input report (default).
    InputReport,
    /// Read the response with HIDIOCGFEATURE.
    FeatureReport,
}

impl ReadStrategy {
    pub fn label(self) -> &'static str {
        match self {
            ReadStrategy::InputReport => "input report",
            ReadStrategy::FeatureReport => "feature report",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "input" | "input-report" | "read" => Some(ReadStrategy::InputReport),
            "feature" | "feature-report" | "get-feature" => Some(ReadStrategy::FeatureReport),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbError {
    pub message: String,
}

impl UsbError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for UsbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for UsbError {}

fn io_error(context: &str, path: &std::path::Path, e: std::io::Error) -> UsbError {
    UsbError::new(format!("{context} {}: {e}", path.display()))
}

/// The second byte addresses the Bragi target, not a physical USB endpoint.
pub fn mode_get_frame(transport: Transport) -> Vec<u8> {
    vec![
        0x00,
        transport.protocol_target(),
        CMD_GET,
        REG_MODE,
    ]
}

pub fn mode_set_frame(transport: Transport, mode: u8) -> Vec<u8> {
    vec![
        0x00,
        transport.protocol_target(),
        CMD_SET,
        REG_MODE,
        0x00,
        mode,
        0x00,
    ]
}

pub fn property_get_frame(transport: Transport, property: u8) -> Vec<u8> {
    vec![0x00, transport.protocol_target(), CMD_GET, property]
}

/// Pad a short command frame to the observed 65-byte output report length.
pub fn padded_output(frame: &[u8]) -> Result<Vec<u8>, UsbError> {
    if frame.len() > OUT_REPORT_LEN {
        return Err(UsbError::new(format!(
            "command frame is {} bytes, max {}",
            frame.len(),
            OUT_REPORT_LEN
        )));
    }
    let mut out = vec![0u8; OUT_REPORT_LEN];
    out[..frame.len()].copy_from_slice(frame);
    Ok(out)
}

pub(crate) fn validate_reply(
    transport: Transport,
    command: u8,
    response: &[u8],
) -> Result<(), UsbError> {
    let route = transport.expected_header()[0];
    if response.len() != IN_REPORT_LEN || response[..3] != [route, command, 0] {
        return Err(UsbError::new(format!(
            "expected 64-byte reply [{route:02x} {command:02x} 00], got {} bytes [{}]",
            response.len(), hex(&response[..response.len().min(8)])
        )));
    }
    Ok(())
}

fn get_value(transport: Transport, response: &[u8]) -> Result<u16, UsbError> {
    validate_reply(transport, CMD_GET, response)?;
    Ok(u16::from_le_bytes([response[3], response[4]]))
}

pub fn parse_mode_response(response: &[u8]) -> Result<u8, UsbError> {
    let transport = match response.first() {
        Some(0) => Transport::Wired,
        Some(1) => Transport::Wireless,
        _ => return Err(UsbError::new("invalid mode reply route")),
    };
    match get_value(transport, response)? {
        mode @ (1 | 2) if response[5] == 0 => Ok(mode as u8),
        value => Err(UsbError::new(format!(
            "invalid mode 0x{value:04x} [{}]; expected 1 or 2", hex(&response[..6])
        ))),
    }
}

pub fn parse_pid_response(response: &[u8]) -> Result<u16, UsbError> {
    let pid = get_value(Transport::Wireless, response)?;
    if pid != PAIRED_CHILD_PID {
        return Err(UsbError::new(format!(
            "paired child PID mismatch: GET 0x12 expected {PAIRED_CHILD_PID:04x}, got {pid:04x} [{}]",
            hex(&response[..6])
        )));
    }
    Ok(pid)
}

/// A control transaction whose expected reply is one of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplyKind {
    ChildPid,
    Mode,
    Ack(u8),
}

impl ReplyKind {
    fn command(self) -> u8 {
        match self {
            Self::ChildPid | Self::Mode => CMD_GET,
            Self::Ack(opcode) => opcode,
        }
    }
}

/// What one received report means for the transaction that is waiting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplyDisposition {
    /// Exact, validated reply for this transaction.
    Expected,
    /// Provably a different report (foreign route/command, stale mode/PID
    /// value, or an error status). Read the next report.
    Stale(String),
    /// Same route and command, but not the validated value. It is never
    /// accepted; it is kept for the final error so a mismatch is not hidden.
    Mismatch(String),
}

/// Classify one 64-byte control report against the expected transaction.
///
/// GET replies do not echo the property, so a stale queued reply can share the
/// `[route, 02, 00]` header with the answer. Only the two known mode values are
/// provably mode reports during identification, and only `1bdb` is a valid
/// child-PID reply. Anything else is reported as a mismatch, never accepted.
pub fn classify_reply(
    transport: Transport,
    expected: ReplyKind,
    bytes: &[u8],
) -> ReplyDisposition {
    let route = transport.expected_header()[0];
    let command = expected.command();
    if bytes.len() < 2 || bytes[..2] != [route, command] {
        return ReplyDisposition::Stale(format!(
            "foreign header [{}]",
            hex(&bytes[..bytes.len().min(8)])
        ));
    }
    if bytes.len() != IN_REPORT_LEN {
        return ReplyDisposition::Stale(format!(
            "{}-byte reply, expected {IN_REPORT_LEN}",
            bytes.len()
        ));
    }
    if bytes[2] != 0 {
        return ReplyDisposition::Stale(format!(
            "device status 0x{:02x} [{}]",
            bytes[2],
            hex(&bytes[..8])
        ));
    }
    match expected {
        ReplyKind::ChildPid => {
            if parse_mode_response(bytes).is_ok() {
                return ReplyDisposition::Stale(format!("stale mode reply [{}]", hex(&bytes[..6])));
            }
            match parse_pid_response(bytes) {
                Ok(_) => ReplyDisposition::Expected,
                Err(e) => ReplyDisposition::Mismatch(e.message),
            }
        }
        ReplyKind::Mode => {
            if transport == Transport::Wireless && parse_pid_response(bytes).is_ok() {
                return ReplyDisposition::Stale(format!("child PID reply [{}]", hex(&bytes[..6])));
            }
            match parse_mode_response(bytes) {
                Ok(_) => ReplyDisposition::Expected,
                Err(e) => ReplyDisposition::Mismatch(e.message),
            }
        }
        ReplyKind::Ack(_) => ReplyDisposition::Expected,
    }
}

/// Read bounded reports until the exact expected reply arrives. A stale or
/// mismatching report never aborts the transaction and is never accepted; the
/// last one is reported if the exact reply does not arrive.
fn collect_reply(
    transport: Transport,
    expected: ReplyKind,
    mut next: impl FnMut() -> Result<Option<Vec<u8>>, UsbError>,
) -> Result<Vec<u8>, UsbError> {
    let mut last = String::from("no report");
    for _ in 0..MAX_REPORTS {
        let Some(bytes) = next()? else {
            break;
        };
        match classify_reply(transport, expected, &bytes) {
            ReplyDisposition::Expected => return Ok(bytes),
            ReplyDisposition::Stale(why) => {
                last = format!("ignored {why}");
            }
            ReplyDisposition::Mismatch(why) => {
                last = format!("rejected {why}");
            }
        }
    }
    Err(UsbError::new(last))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Bounded control interface for one Scimitar or Slipstream receiver.
pub trait ScimitarControl {
    fn transport(&self) -> Transport;
    fn get_mode(&mut self) -> Result<u8, UsbError>;
    fn set_mode(&mut self, mode: u8) -> Result<(), UsbError>;
    fn get_paired_pid(&mut self) -> Result<u16, UsbError>;
    /// Write a command payload framed as `[00, target] + payload` and read a
    /// response. Used by the volatile lighting sequence.
    fn request(&mut self, payload: &[u8], response_len: usize) -> Result<Vec<u8>, UsbError>;
    fn close(&mut self);
}

const IOC_READ: u32 = 2;
const IOC_WRITE: u32 = 1;

const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> c_ulong {
    ((dir << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | nr as u32) as c_ulong
}

fn hid_get_feature_request(len: usize) -> c_ulong {
    ioc(IOC_READ | IOC_WRITE, b'H', 0x07, len)
}

/// Real hidraw control backend for control interface 1.
pub struct HidrawControl {
    file: Option<File>,
    transport: Transport,
    path: PathBuf,
    strategy: ReadStrategy,
}

impl HidrawControl {
    pub fn open(info: &UsbMatch, strategy: ReadStrategy) -> Result<Self, UsbError> {
        let expected_pid = match info.transport {
            Transport::Wired => SCIMITAR_PID,
            Transport::Wireless => SLIPSTREAM_PID,
        };
        if info.vid != CORSAIR_VID || info.pid != expected_pid || info.control_interface != 1
            || info.protocol_target != info.transport.protocol_target()
        {
            return Err(UsbError::new("unexpected USB identity or control interface"));
        }
        let path = info.control_hidraw.clone().ok_or_else(|| {
            UsbError::new(
                "control interface 1 has no hidraw node (check the interface and permissions)",
            )
        })?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|e| {
                io_error(
                    "open control hidraw (needs read/write access; see README)",
                    &path,
                    e,
                )
            })?;
        file.try_lock().map_err(|e| {
            UsbError::new(format!("cannot lock {} for exclusive control: {e}", path.display()))
        })?;
        // Check the opened descriptor too: hidraw numbers can be reused after hotplug.
        #[repr(C)]
        #[derive(Default)]
        struct RawInfo { bus: u32, vendor: u16, product: u16 }
        let mut raw = RawInfo::default();
        let request = ioc(IOC_READ, b'H', 0x03, std::mem::size_of::<RawInfo>());
        if unsafe { libc::ioctl(file.as_raw_fd(), request, &mut raw) } < 0 {
            return Err(io_error("HIDIOCGRAWINFO", &path, std::io::Error::last_os_error()));
        }
        if (raw.bus, raw.vendor, raw.product) != (3, CORSAIR_VID, expected_pid) {
            return Err(UsbError::new("control node changed since detection; refresh the device"));
        }
        Ok(Self {
            file: Some(file),
            transport: info.transport,
            path,
            strategy,
        })
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    fn file(&self) -> Result<&File, UsbError> {
        self.file.as_ref().ok_or_else(|| UsbError::new("control interface closed"))
    }

    fn write_frame(&self, frame: &[u8]) -> Result<(), UsbError> {
        let out = padded_output(frame)?;
        // One write is one HID report. Never send a short write's suffix as a command.
        let n = self.file()?.write(&out)
            .map_err(|e| io_error("write control report to", &self.path, e))?;
        if n != OUT_REPORT_LEN {
            return Err(UsbError::new(format!("short control write: {n} of {OUT_REPORT_LEN}")));
        }
        Ok(())
    }

    fn read_queued(&self) -> Result<Option<Vec<u8>>, UsbError> {
        // An extra byte makes oversized input reports distinguishable from 64-byte ones.
        let mut buf = [0u8; IN_REPORT_LEN + 1];
        match self.file()?.read(&mut buf) {
            Ok(0) => Err(UsbError::new("control hidraw returned EOF")),
            Ok(n) => Ok(Some(buf[..n].to_vec())),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(io_error("read control hidraw", &self.path, e)),
        }
    }

    fn drain(&self) -> Result<(), UsbError> {
        for _ in 0..MAX_REPORTS {
            if self.read_queued()?.is_none() {
                return Ok(());
            }
        }
        Err(UsbError::new("control queue did not clear; another controller may be active"))
    }

    fn read_input_report(&self, deadline: Instant) -> Result<Option<Vec<u8>>, UsbError> {
        let fd = self.file()?.as_raw_fd();
        loop {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return Ok(None);
            };
            let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            let rc = unsafe { libc::poll(&mut pfd, 1, left.as_millis() as c_int + 1) };
            if rc == 0 {
                return Ok(None);
            }
            if rc < 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(io_error("poll control hidraw", &self.path, e));
            }
            if pfd.revents != libc::POLLIN {
                return Err(UsbError::new(format!("control poll error 0x{:x}", pfd.revents)));
            }
            if let Some(report) = self.read_queued()? {
                return Ok(Some(report));
            }
        }
    }

    fn read_feature_report(&self) -> Result<Vec<u8>, UsbError> {
        let mut buf = vec![0u8; IN_REPORT_LEN];
        let request = hid_get_feature_request(buf.len());
        let rc = unsafe {
            libc::ioctl(
                self.file()?.as_raw_fd(),
                request,
                buf.as_mut_ptr() as *mut libc::c_void,
            )
        };
        if rc < 0 {
            return Err(io_error(
                "HIDIOCGFEATURE on control hidraw",
                &self.path,
                std::io::Error::last_os_error(),
            ));
        }
        buf.truncate(rc as usize);
        Ok(buf)
    }

    fn request_frame(&mut self, frame: &[u8], expected: ReplyKind) -> Result<Vec<u8>, UsbError> {
        let attempts = if matches!(expected, ReplyKind::Ack(_)) { 1 } else { 2 };
        let start = Instant::now();
        let mut last = String::from("no report");
        for attempt in 1..=attempts {
            let deadline = start + CONTROL_TIMEOUT * attempt / attempts;
            // Drop replies that were already queued before this transaction.
            self.drain()?;
            if Instant::now() >= deadline {
                break;
            }
            self.write_frame(frame)?;
            let result = match self.strategy {
                ReadStrategy::InputReport => collect_reply(self.transport, expected, || {
                    self.read_input_report(deadline)
                }),
                ReadStrategy::FeatureReport => {
                    let response = self.read_feature_report()?;
                    match classify_reply(self.transport, expected, &response) {
                        ReplyDisposition::Expected => Ok(response),
                        ReplyDisposition::Stale(why) => Err(UsbError::new(format!("ignored {why}"))),
                        ReplyDisposition::Mismatch(why) => Err(UsbError::new(format!("rejected {why}"))),
                    }
                }
            };
            match result {
                Ok(response) => return Ok(response),
                Err(e) => last = e.message,
            }
        }
        Err(UsbError::new(format!(
            "{}: no validated {expected:?} reply for [{}] after {attempts} attempt(s); {last}",
            self.path.display(), hex(&frame[..frame.len().min(4)])
        )))
    }
}

impl ScimitarControl for HidrawControl {
    fn transport(&self) -> Transport {
        self.transport
    }

    fn get_mode(&mut self) -> Result<u8, UsbError> {
        let response = self.request_frame(&mode_get_frame(self.transport), ReplyKind::Mode)?;
        parse_mode_response(&response)
    }

    fn set_mode(&mut self, mode: u8) -> Result<(), UsbError> {
        if !matches!(mode, MODE_HARDWARE | MODE_SOFTWARE) {
            return Err(UsbError::new(format!("unsupported mode {mode}")));
        }
        self.request_frame(&mode_set_frame(self.transport, mode), ReplyKind::Ack(CMD_SET))?;
        Ok(())
    }

    fn get_paired_pid(&mut self) -> Result<u16, UsbError> {
        if self.transport != Transport::Wireless {
            return Err(UsbError::new("paired PID requires the wireless receiver"));
        }
        let response = self.request_frame(
            &property_get_frame(self.transport, PROPERTY_PID),
            ReplyKind::ChildPid,
        )?;
        parse_pid_response(&response)
    }

    fn request(&mut self, payload: &[u8], response_len: usize) -> Result<Vec<u8>, UsbError> {
        if response_len != IN_REPORT_LEN
            || !(payload == crate::lighting::OPEN_PAYLOAD
                || payload == crate::lighting::CLOSE_PAYLOAD
                || (payload.len() == 18 && payload[..6] == [6, 0, 12, 0, 0, 0]))
        {
            return Err(UsbError::new("unsupported lighting request"));
        }
        let frame = crate::lighting::frame(self.transport, payload);
        self.request_frame(&frame, ReplyKind::Ack(payload[0]))
    }

    fn close(&mut self) {
        self.file.take();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetBehavior {
    Apply,
    /// SET is acknowledged but the device keeps its mode (readback mismatch).
    Ignore,
    Fail,
}

/// Scripted control backend for tests and `--selftest`. Never touches hardware.
#[derive(Clone, Debug)]
pub struct FakeScimitar {
    pub transport: Transport,
    pub mode: u8,
    pub paired_pid: u16,
    pub writes: Vec<Vec<u8>>,
    /// Full logical lighting frames.
    pub frames: Vec<Vec<u8>>,
    /// Scripted responses for `request`; successful command ACKs when empty.
    pub responses: VecDeque<Vec<u8>>,
    pub reads: usize,
    /// Scripted GET mode values, consumed before the real `mode`.
    pub mode_reads: VecDeque<u8>,
    pub set_behaviors: VecDeque<SetBehavior>,
    pub get_mode_failures: usize,
    pub pid_failure: bool,
    pub fail_next_close: bool,
    pub closed: bool,
}

impl FakeScimitar {
    pub fn new(transport: Transport) -> Self {
        Self {
            transport,
            mode: MODE_HARDWARE,
            paired_pid: PAIRED_CHILD_PID,
            writes: Vec::new(),
            frames: Vec::new(),
            responses: VecDeque::new(),
            reads: 0,
            mode_reads: VecDeque::new(),
            set_behaviors: VecDeque::new(),
            get_mode_failures: 0,
            pid_failure: false,
            fail_next_close: false,
            closed: false,
        }
    }

    pub fn with_mode(transport: Transport, mode: u8) -> Self {
        let mut fake = Self::new(transport);
        fake.mode = mode;
        fake
    }
}

impl ScimitarControl for FakeScimitar {
    fn transport(&self) -> Transport {
        self.transport
    }

    fn get_mode(&mut self) -> Result<u8, UsbError> {
        self.reads += 1;
        if self.get_mode_failures > 0 {
            self.get_mode_failures -= 1;
            return Err(UsbError::new("fake GET mode failure"));
        }
        Ok(self.mode_reads.pop_front().unwrap_or(self.mode))
    }

    fn set_mode(&mut self, mode: u8) -> Result<(), UsbError> {
        self.writes.push(mode_set_frame(self.transport, mode));
        match self.set_behaviors.pop_front().unwrap_or(SetBehavior::Apply) {
            SetBehavior::Apply => {
                self.mode = mode;
                Ok(())
            }
            SetBehavior::Ignore => Ok(()),
            SetBehavior::Fail => Err(UsbError::new("fake SET mode failure")),
        }
    }

    fn get_paired_pid(&mut self) -> Result<u16, UsbError> {
        self.reads += 1;
        if self.pid_failure {
            Err(UsbError::new("fake GET PID failure"))
        } else {
            Ok(self.paired_pid)
        }
    }

    fn request(&mut self, payload: &[u8], response_len: usize) -> Result<Vec<u8>, UsbError> {
        self.frames.push(crate::lighting::frame(self.transport, payload));
        self.reads += 1;
        if payload == crate::lighting::CLOSE_PAYLOAD && self.fail_next_close {
            self.fail_next_close = false;
            return Err(UsbError::new("fake CLOSE failure"));
        }
        Ok(self.responses.pop_front().unwrap_or_else(|| {
            let mut ack = vec![0; response_len];
            ack[..2].copy_from_slice(&[self.transport.expected_header()[0], payload[0]]);
            ack
        }))
    }

    fn close(&mut self) {
        self.closed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_frames_match_evidence() {
        assert_eq!(mode_get_frame(Transport::Wired), vec![0x00, 0x08, 0x02, 0x03]);
        assert_eq!(
            mode_set_frame(Transport::Wired, 2),
            vec![0x00, 0x08, 0x01, 0x03, 0x00, 0x02, 0x00]
        );
        assert_eq!(
            mode_set_frame(Transport::Wireless, 2),
            vec![0x00, 0x09, 0x01, 0x03, 0x00, 0x02, 0x00]
        );
        let padded = padded_output(&mode_get_frame(Transport::Wired)).unwrap();
        assert_eq!(padded.len(), 65);
        assert_eq!(&padded[..4], &[0x00, 0x08, 0x02, 0x03]);
        assert!(padded[4..].iter().all(|b| *b == 0));
    }

    #[test]
    fn parses_verified_responses() {
        let mut wired = vec![0u8; 64];
        wired[..5].copy_from_slice(&[0x00, 0x02, 0x00, 0x01, 0x00]);
        assert_eq!(parse_mode_response(&wired).unwrap(), 1);

        let mut wireless = vec![0u8; 64];
        wireless[..6].copy_from_slice(&[0x01, 0x02, 0x00, 0x02, 0x00, 0x00]);
        assert_eq!(parse_mode_response(&wireless).unwrap(), 2);

        let mut pid = vec![0u8; 64];
        pid[..6].copy_from_slice(&[0x01, 0x02, 0x00, 0xdb, 0x1b, 0x00]);
        assert_eq!(parse_pid_response(&pid).unwrap(), 0x1bdb);
        assert!(parse_pid_response(&[0x01, 0x01, 0x00, 0xdb, 0x1b]).is_err());
    }

    fn report(bytes: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; IN_REPORT_LEN];
        out[..bytes.len()].copy_from_slice(bytes);
        out
    }

    fn exact_child() -> Vec<u8> {
        report(&[0x01, 0x02, 0x00, 0xdb, 0x1b, 0x00])
    }

    #[test]
    fn pid_query_filters_stale_mode_then_set_ack_then_accepts_exact_child() {
        let mut replies = VecDeque::from([
            report(&[0x01, 0x02, 0x00, 0x01, 0x00]),
            report(&[0x01, 0x01, 0x00]),
            exact_child(),
        ]);
        let mut next = || Ok(replies.pop_front());
        let got = collect_reply(Transport::Wireless, ReplyKind::ChildPid, &mut next).unwrap();
        assert_eq!(got, exact_child());
    }

    #[test]
    fn pid_query_never_accepts_a_wrong_pid() {
        let mut replies = VecDeque::from([report(&[0x01, 0x02, 0x00, 0xdc, 0x1b, 0x00])]);
        let mut next = || Ok(replies.pop_front());
        let err = collect_reply(Transport::Wireless, ReplyKind::ChildPid, &mut next).unwrap_err();
        assert!(err.message.contains("1bdc"), "{}", err.message);
        assert!(err.message.contains("expected 1bdb"), "{}", err.message);
    }

    #[test]
    fn mode_query_filters_child_pid_reply_and_accepts_mode() {
        let mut replies = VecDeque::from([
            exact_child(),
            report(&[0x01, 0x02, 0x00, 0x02, 0x00, 0x00]),
        ]);
        let mut next = || Ok(replies.pop_front());
        let got = collect_reply(Transport::Wireless, ReplyKind::Mode, &mut next).unwrap();
        assert_eq!(parse_mode_response(&got).unwrap(), 2);
    }

    #[test]
    fn set_ack_is_classified_for_ack_only() {
        let ack = report(&[0x01, 0x01, 0x00]);
        assert_eq!(
            classify_reply(Transport::Wireless, ReplyKind::Ack(CMD_SET), &ack),
            ReplyDisposition::Expected
        );
        assert!(matches!(
            classify_reply(Transport::Wireless, ReplyKind::ChildPid, &ack),
            ReplyDisposition::Stale(_)
        ));
        assert!(matches!(
            classify_reply(Transport::Wireless, ReplyKind::Mode, &ack),
            ReplyDisposition::Stale(_)
        ));
    }

    #[test]
    fn stale_mode_reply_is_not_a_child_pid_reply() {
        let stale = report(&[0x01, 0x02, 0x00, 0x01, 0x00]);
        assert!(matches!(
            classify_reply(Transport::Wireless, ReplyKind::ChildPid, &stale),
            ReplyDisposition::Stale(_)
        ));
        assert_eq!(
            classify_reply(Transport::Wireless, ReplyKind::Mode, &stale),
            ReplyDisposition::Expected
        );
    }

    #[test]
    fn exact_child_reply_is_accepted_and_wrong_value_is_a_mismatch() {
        assert_eq!(
            classify_reply(Transport::Wireless, ReplyKind::ChildPid, &exact_child()),
            ReplyDisposition::Expected
        );
        let wrong = report(&[0x01, 0x02, 0x00, 0x34, 0x12, 0x00]);
        assert!(matches!(
            classify_reply(Transport::Wireless, ReplyKind::ChildPid, &wrong),
            ReplyDisposition::Mismatch(_)
        ));
    }

    #[test]
    fn error_status_is_never_accepted() {
        let status = report(&[0x01, 0x02, 0x03, 0xdb, 0x1b, 0x00]);
        assert!(matches!(
            classify_reply(Transport::Wireless, ReplyKind::ChildPid, &status),
            ReplyDisposition::Stale(_)
        ));
        assert!(matches!(
            classify_reply(Transport::Wireless, ReplyKind::Ack(CMD_SET), &report(&[0x01, 0x01, 0x03])),
            ReplyDisposition::Stale(_)
        ));
    }
}
