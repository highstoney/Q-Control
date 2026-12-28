//! Bounded, explicit device-control session.
//!
//! Starting a session verifies the device identity (wireless paired-child PID),
//! reads the current mode, switches to mode 2 if needed and verifies the
//! readback. Stopping restores the mode that was found on entry and verifies it.
//! Mode changes and explicit volatile lighting transfers are recorded.
//!
//! The session is bounded by a maximum lifetime and is restored on user stop,
//! timeout, reconnect/device loss, SIGTERM/SIGINT and normal application exit
//! (the reconnect case may fail to restore if the device is physically gone;
//! that is reported, never hidden).

use crate::detect::UsbMatch;
use crate::input::Transport;
use crate::lighting::{self, Rgb};
use crate::usb::{
    hex, mode_set_frame, validate_reply, ScimitarControl, UsbError, MODE_HARDWARE,
    MODE_SOFTWARE, PAIRED_CHILD_PID,
};
use std::time::Duration;

/// Keep software mode alive while a session is active. The standalone
/// diagnostic uses the same 12-second cadence.
pub const MODE_HEARTBEAT: Duration = Duration::from_secs(12);
/// After failures, back off 12 -> 24 -> 48 seconds (never unbounded writes).
const HEARTBEAT_RETRY_MAX_SHIFT: u32 = 2;
/// The control log is an audit trail, not an infinite buffer.
const SESSION_LOG_LIMIT: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlLogKind {
    Open,
    Write,
    Read,
    Verify,
    Info,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlLogEntry {
    pub at: Duration,
    pub kind: ControlLogKind,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    User,
    Timeout,
    Reconnect,
    Shutdown,
    Signal,
    DeviceError,
}

impl StopReason {
    pub fn label(self) -> &'static str {
        match self {
            StopReason::User => "user stop",
            StopReason::Timeout => "session timeout",
            StopReason::Reconnect => "device reconnect/loss",
            StopReason::Shutdown => "application exit",
            StopReason::Signal => "SIGTERM/SIGINT",
            StopReason::DeviceError => "device error",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopOutcome {
    Restored { prior_mode: u8, verified: bool },
    Failed { prior_mode: u8, error: String },
    Kept { prior_mode: u8 },
    AlreadyStopped,
}

impl StopOutcome {
    pub fn summary(&self) -> String {
        match self {
            StopOutcome::Restored {
                prior_mode,
                verified,
            } => format!(
                "prior mode {prior_mode} restored{}",
                if *verified { " and verified" } else { " (unverified)" }
            ),
            StopOutcome::Failed { prior_mode, error } => {
                format!("could not restore prior mode {prior_mode}: {error}")
            }
            StopOutcome::Kept { prior_mode } => format!(
                "software mode kept (prior {prior_mode}); applied lighting stays on"
            ),
            StopOutcome::AlreadyStopped => "session already stopped".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionError {
    pub message: String,
}

impl SessionError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SessionError {}

pub struct ControlSession {
    device: UsbMatch,
    control: Box<dyn ScimitarControl>,
    prior_mode: u8,
    last_mode: Option<u8>,
    started: Duration,
    max_duration: Duration,
    active: bool,
    log: Vec<ControlLogEntry>,
    mode_writes: Vec<Vec<u8>>,
    lighting_frames: Vec<Vec<u8>>,
    lighting_open: bool,
    lighting_open_status: Vec<u8>,
    last_applied_lighting: Option<[Rgb; 2]>,
    last_heartbeat: Duration,
    heartbeat_failures: u32,
    mode_healthy: bool,
    stop_reason: Option<StopReason>,
}

/// Result of one bounded mode keep-alive attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeartbeatOutcome {
    /// Mode 2 confirmed; nothing else to do.
    Kept,
    /// Software mode had been lost, was restored and the last colours were
    /// reapplied on a fresh lighting handle.
    Recovered,
    /// Mode was restored but the lighting could not be reapplied.
    LightingFailed(String),
    /// Mode could not be kept this round (reported, retried with backoff).
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LightingReport {
    pub zones: [Rgb; 2],
    pub open_status: Vec<u8>,
    pub write_status: Vec<u8>,
}

impl LightingReport {
    pub fn status_summary(&self) -> String {
        format!(
            "OPEN ACK [{}], WRITE ACK [{}], handle kept open so the colours stay lit (closed on session stop)",
            short_hex(&self.open_status),
            short_hex(&self.write_status)
        )
    }
}

fn short_hex(bytes: &[u8]) -> String {
    let shown = bytes.len().min(8);
    let mut text = hex(&bytes[..shown]);
    if bytes.len() > shown {
        text.push_str(" ...");
    }
    text
}

/// Never authorize a write to an unidentified child, including a rollback
/// after a disconnect or a device change on a still-connected receiver.
pub fn verify_child(control: &mut dyn ScimitarControl) -> Result<(), UsbError> {
    if control.transport() == Transport::Wireless {
        let pid = control.get_paired_pid()?;
        if pid != PAIRED_CHILD_PID {
            return Err(UsbError::new(format!(
                "paired child PID mismatch: GET 0x12 expected {PAIRED_CHILD_PID:04x}, got {pid:04x}"
            )));
        }
    }
    Ok(())
}

/// Read the mode twice and require the replies to agree. A single stale queued
/// reply must never become the recorded prior mode that a later restore trusts.
fn read_mode_stable(control: &mut dyn ScimitarControl) -> Result<u8, UsbError> {
    let first = control.get_mode()?;
    match control.get_mode() {
        Ok(second) if second == first => Ok(first),
        Ok(second) => Err(UsbError::new(format!(
            "unstable GET mode replies: {first} then {second}; refusing to guess"
        ))),
        Err(e) => Err(UsbError::new(format!(
            "GET mode confirmation failed after {first}: {e}"
        ))),
    }
}

/// After a SET, allow one bounded read-only re-read so a stale queued reply
/// cannot fail the readback. Only `expected` is ever success.
fn read_mode_after_set(control: &mut dyn ScimitarControl, expected: u8) -> Result<u8, UsbError> {
    let mut last_mode = None;
    let mut last_error = None;
    for _ in 0..2 {
        match control.get_mode() {
            Ok(mode) => {
                last_mode = Some(mode);
                last_error = None;
                if mode == expected {
                    return Ok(mode);
                }
            }
            Err(e) => last_error = Some(e),
        }
    }
    match last_mode {
        Some(mode) => Ok(mode),
        None => Err(last_error.unwrap_or_else(|| UsbError::new("no GET mode reply"))),
    }
}

impl ControlSession {
    pub fn start(
        device: UsbMatch,
        mut control: Box<dyn ScimitarControl>,
        now: Duration,
        max_duration: Duration,
    ) -> Result<Self, SessionError> {
        let mut log = Vec::new();
        let mut mode_writes = Vec::new();
        let at = now;
        log.push(ControlLogEntry {
            at,
            kind: ControlLogKind::Open,
            text: format!(
                "open control interface {} ({}) hidraw {}",
                device.control_interface,
                device.transport.label(),
                device
                    .control_hidraw
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "none".into())
            ),
        });
        if control.transport() != device.transport {
            control.close();
            return Err(SessionError::new(
                "control backend transport does not match detected device",
            ));
        }

        if let Err(e) = verify_child(control.as_mut()) {
            control.close();
            return Err(SessionError::new(format!("could not verify paired child PID: {e}")));
        }
        if device.transport == Transport::Wireless {
            log.push(ControlLogEntry {
                at,
                kind: ControlLogKind::Verify,
                text: format!("GET property 0x12 paired PID -> {PAIRED_CHILD_PID:04x} verified"),
            });
        } else {
            log.push(ControlLogEntry {
                at,
                kind: ControlLogKind::Info,
                text: "wired transport: no paired-child property".into(),
            });
        }

        let prior_mode = match read_mode_stable(control.as_mut()) {
            Ok(mode @ (MODE_HARDWARE | MODE_SOFTWARE)) => mode,
            Ok(mode) => {
                control.close();
                return Err(SessionError::new(format!("unsupported initial mode {mode}; no SET")));
            }
            Err(e) => {
                control.close();
                return Err(SessionError::new(format!("could not read initial mode: {e}")));
            }
        };
        log.push(ControlLogEntry {
            at,
            kind: ControlLogKind::Read,
            text: format!("GET mode -> {prior_mode}"),
        });

        if prior_mode != MODE_SOFTWARE {
            let frame = mode_set_frame(device.transport, MODE_SOFTWARE);
            log.push(ControlLogEntry {
                at,
                kind: ControlLogKind::Write,
                text: format!("SET mode 2: [{}]", hex(&frame)),
            });
            mode_writes.push(frame);
            if let Err(e) = control.set_mode(MODE_SOFTWARE) {
                let restore = restore_mode(&mut control, device.transport, prior_mode, at, &mut log);
                control.close();
                return Err(SessionError::new(format!(
                    "SET mode 2 failed: {e}; restore attempt: {restore}"
                )));
            }
            match read_mode_after_set(control.as_mut(), MODE_SOFTWARE) {
                Ok(mode) => {
                    log.push(ControlLogEntry {
                        at,
                        kind: ControlLogKind::Verify,
                        text: format!("GET mode readback -> {mode} (expected 2)"),
                    });
                    if mode != MODE_SOFTWARE {
                        let restore =
                            restore_mode(&mut control, device.transport, prior_mode, at, &mut log);
                        control.close();
                        return Err(SessionError::new(format!(
                            "mode readback was {mode}, expected 2; restore attempt: {restore}"
                        )));
                    }
                }
                Err(e) => {
                    let restore = restore_mode(&mut control, device.transport, prior_mode, at, &mut log);
                    control.close();
                    return Err(SessionError::new(format!(
                        "mode readback failed: {e}; restore attempt: {restore}"
                    )));
                }
            }
        } else {
            log.push(ControlLogEntry {
                at,
                kind: ControlLogKind::Info,
                text: "mode already 2; no mode write on start".into(),
            });
        }

        Ok(Self {
            device,
            control,
            prior_mode,
            last_mode: Some(MODE_SOFTWARE),
            started: now,
            max_duration,
            active: true,
            log,
            mode_writes,
            lighting_frames: Vec::new(),
            lighting_open: false,
            lighting_open_status: Vec::new(),
            last_applied_lighting: None,
            last_heartbeat: now,
            heartbeat_failures: 0,
            mode_healthy: true,
            stop_reason: None,
        })
    }

    pub fn device(&self) -> &UsbMatch {
        &self.device
    }

    pub fn prior_mode(&self) -> u8 {
        self.prior_mode
    }

    pub fn last_mode(&self) -> Option<u8> {
        self.last_mode
    }

    pub fn started_at(&self) -> Duration {
        self.started
    }

    pub fn max_duration(&self) -> Duration {
        self.max_duration
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn expired(&self, now: Duration) -> bool {
        self.active && now.saturating_sub(self.started) >= self.max_duration
    }

    pub fn remaining(&self, now: Duration) -> Duration {
        self.max_duration
            .saturating_sub(now.saturating_sub(self.started))
    }

    pub fn log(&self) -> &[ControlLogEntry] {
        &self.log
    }

    /// Every mode SET frame attempted during this session, in order.
    pub fn mode_writes(&self) -> &[Vec<u8>] {
        &self.mode_writes
    }

    pub fn stop_reason(&self) -> Option<StopReason> {
        self.stop_reason
    }

    /// Logical lighting frames attempted in this session, in order.
    pub fn lighting_frames(&self) -> &[Vec<u8>] {
        &self.lighting_frames
    }

    pub fn lighting_handle_open(&self) -> bool {
        self.lighting_open
    }

    /// Whether the last mode keep-alive (or start) left mode 2 confirmed.
    pub fn mode_healthy(&self) -> bool {
        self.mode_healthy
    }

    fn record(&mut self, at: Duration, kind: ControlLogKind, text: String) {
        if self.log.len() >= SESSION_LOG_LIMIT {
            self.log.drain(0..SESSION_LOG_LIMIT / 4);
        }
        self.log.push(ControlLogEntry { at, kind, text });
    }

    /// Keep software mode alive while the session is active.
    ///
    /// At most one attempt per interval (12 s, backing off to 24/48 s after
    /// failures), never after Stop. The exact wireless child is re-verified
    /// before any SET and the SET ACK is consumed by the normal transaction.
    /// If the mode was confirmed lost, the lighting handle is reopened and the
    /// last applied logo/side colours are rewritten.
    pub fn heartbeat(&mut self, now: Duration) -> Option<HeartbeatOutcome> {
        if !self.active {
            return None;
        }
        let interval = MODE_HEARTBEAT * (1 << self.heartbeat_failures.min(HEARTBEAT_RETRY_MAX_SHIFT));
        if now.saturating_sub(self.last_heartbeat) < interval {
            return None;
        }
        self.last_heartbeat = now;

        if let Err(e) = verify_child(self.control.as_mut()) {
            self.heartbeat_failures += 1;
            self.mode_healthy = false;
            self.record(now, ControlLogKind::Error, format!("mode heartbeat refused: {e}"));
            return Some(HeartbeatOutcome::Failed(format!("refused: {e}")));
        }

        // Read-only look first: only a confirmed wrong mode justifies
        // reopening the lighting handle after recovery.
        let observed = self.control.get_mode();
        let mode_lost = matches!(observed.as_ref(), Ok(mode) if *mode != MODE_SOFTWARE);

        let frame = mode_set_frame(self.device.transport, MODE_SOFTWARE);
        self.mode_writes.push(frame.clone());
        self.record(
            now,
            ControlLogKind::Write,
            format!("heartbeat SET mode 2: [{}]", hex(&frame)),
        );
        if let Err(e) = self.control.set_mode(MODE_SOFTWARE) {
            self.heartbeat_failures += 1;
            self.mode_healthy = false;
            self.record(
                now,
                ControlLogKind::Error,
                format!("mode heartbeat SET failed: {e}"),
            );
            return Some(HeartbeatOutcome::Failed(format!("SET failed: {e}")));
        }

        match read_mode_after_set(self.control.as_mut(), MODE_SOFTWARE) {
            Ok(MODE_SOFTWARE) => {
                self.last_mode = Some(MODE_SOFTWARE);
                self.mode_healthy = true;
                self.heartbeat_failures = 0;
                self.record(
                    now,
                    ControlLogKind::Verify,
                    format!(
                        "heartbeat readback -> 2{}",
                        match &observed {
                            Ok(mode) => format!(" (was {mode})"),
                            Err(e) => format!(" (previous GET failed: {e})"),
                        }
                    ),
                );
                if mode_lost && self.last_applied_lighting.is_some() {
                    match self.reapply_lighting(now) {
                        Ok(()) => Some(HeartbeatOutcome::Recovered),
                        Err(e) => Some(HeartbeatOutcome::LightingFailed(e.to_string())),
                    }
                } else {
                    Some(HeartbeatOutcome::Kept)
                }
            }
            Ok(other) => {
                self.heartbeat_failures += 1;
                self.mode_healthy = false;
                self.record(
                    now,
                    ControlLogKind::Error,
                    format!("heartbeat readback was {other}, expected 2"),
                );
                Some(HeartbeatOutcome::Failed(format!("readback was {other}")))
            }
            Err(e) => {
                self.heartbeat_failures += 1;
                self.mode_healthy = false;
                self.record(
                    now,
                    ControlLogKind::Error,
                    format!("heartbeat readback failed: {e}"),
                );
                Some(HeartbeatOutcome::Failed(format!("readback failed: {e}")))
            }
        }
    }

    fn reapply_lighting(&mut self, at: Duration) -> Result<(), UsbError> {
        let Some(zones) = self.last_applied_lighting else {
            return Ok(());
        };
        if self.lighting_open {
            // A lost mode invalidates the handle. Close it best-effort; even a
            // failed close must not make us reuse a handle the device dropped.
            if let Err(e) = self.try_close_lighting(at) {
                self.record(
                    at,
                    ControlLogKind::Error,
                    format!("stale lighting handle close failed: {e}; forcing reopen"),
                );
                self.lighting_open = false;
                self.lighting_open_status.clear();
            }
        }
        self.apply_lighting(zones, at).map(|_| ())
    }

    fn lighting_ack(&mut self, payload: &[u8]) -> Result<Vec<u8>, UsbError> {
        let response = self.control.request(payload, 64)?;
        validate_reply(self.device.transport, payload[0], &response)?;
        Ok(response)
    }

    fn try_close_lighting(&mut self, at: Duration) -> Result<(), UsbError> {
        if !self.lighting_open {
            return Ok(());
        }
        let frame = lighting::frame(self.device.transport, &lighting::CLOSE_PAYLOAD);
        self.lighting_frames.push(frame.clone());
        self.log.push(ControlLogEntry {
            at,
            kind: ControlLogKind::Write,
            text: format!("lighting CLOSE: [{}]", hex(&frame)),
        });
        match self.lighting_ack(&lighting::CLOSE_PAYLOAD) {
            Ok(ack) => {
                self.lighting_open = false;
                self.lighting_open_status.clear();
                self.log.push(ControlLogEntry {
                    at,
                    kind: ControlLogKind::Verify,
                    text: format!("lighting CLOSE ACK [{}]", short_hex(&ack)),
                });
                Ok(())
            }
            Err(e) => {
                self.log.push(ControlLogEntry {
                    at,
                    kind: ControlLogKind::Error,
                    text: format!("lighting CLOSE failed: {e}"),
                });
                Err(e)
            }
        }
    }

    /// Explicit user action: write the two requested zone colours to the
    /// volatile lighting resource. Requires an active session (mode 2).
    /// The lighting handle is kept open after the write, because the device
    /// only displays the colour while the handle is open; it is closed when
    /// the session stops. Never saves an onboard profile and never changes
    /// key assignments.
    pub fn apply_lighting(
        &mut self,
        zones: [Rgb; 2],
        at: Duration,
    ) -> Result<LightingReport, UsbError> {
        if !self.active || self.expired(at) {
            return Err(UsbError::new("control session is not active"));
        }
        verify_child(self.control.as_mut())?;

        let open_status = if self.lighting_open {
            // The handle stays open between applies; only rewrite the colour.
            self.lighting_open_status.clone()
        } else {
            self.lighting_open = true;
            let open_frame = lighting::frame(self.device.transport, &lighting::OPEN_PAYLOAD);
            self.lighting_frames.push(open_frame.clone());
            self.log.push(ControlLogEntry {
                at,
                kind: ControlLogKind::Write,
                text: format!("lighting OPEN handle 0 resource 1: [{}]", hex(&open_frame)),
            });
            match self.lighting_ack(&lighting::OPEN_PAYLOAD) {
                Ok(response) => {
                    self.log.push(ControlLogEntry {
                        at,
                        kind: ControlLogKind::Read,
                        text: format!("lighting OPEN status [{}]", hex(&response)),
                    });
                    self.lighting_open_status = response.clone();
                    response
                }
                Err(e) => {
                    let close = self.try_close_lighting(at);
                    return Err(UsbError::new(format!(
                        "lighting OPEN failed: {e}; close: {}",
                        close.map(|_| "ok".to_string()).unwrap_or_else(|e| e.to_string())
                    )));
                }
            }
        };

        let write_status = match self.write_lighting(zones, at) {
            Ok(status) => status,
            Err(e) => {
                let close = self.try_close_lighting(at);
                return Err(UsbError::new(format!(
                    "lighting WRITE failed: {e}; close: {}",
                    close.map(|_| "ok".to_string()).unwrap_or_else(|e| e.to_string())
                )));
            }
        };

        self.last_applied_lighting = Some(zones);
        Ok(LightingReport {
            zones,
            open_status,
            write_status,
        })
    }

    /// One WRITE of both zones on the already-open lighting handle.
    fn write_lighting(&mut self, zones: [Rgb; 2], at: Duration) -> Result<Vec<u8>, UsbError> {
        let write = lighting::write_payload(zones);
        let write_frame = lighting::frame(self.device.transport, &write);
        self.lighting_frames.push(write_frame.clone());
        self.log.push(ControlLogEntry {
            at,
            kind: ControlLogKind::Write,
            text: format!("lighting WRITE 2 zones: [{}]", hex(&write_frame)),
        });
        let status = self.lighting_ack(&write)?;
        self.log.push(ControlLogEntry {
            at,
            kind: ControlLogKind::Read,
            text: format!("lighting WRITE status [{}]", hex(&status)),
        });
        Ok(status)
    }

    pub fn stop(&mut self, now: Duration, reason: StopReason) -> StopOutcome {
        if !self.active {
            return StopOutcome::AlreadyStopped;
        }
        self.active = false;
        self.stop_reason = Some(reason);
        self.log.push(ControlLogEntry {
            at: now,
            kind: ControlLogKind::Info,
            text: format!("stopping session: {}", reason.label()),
        });
        if matches!(reason, StopReason::Shutdown | StopReason::Signal)
            && self.last_applied_lighting.is_some()
        {
            // The user applied a colour and is now exiting. Restoring the prior
            // mode would hand lighting back to the hardware profile and turn
            // the applied colour off, so keep software mode on purpose.
            if self.lighting_open {
                let _ = self.try_close_lighting(now);
            }
            self.log.push(ControlLogEntry {
                at: now,
                kind: ControlLogKind::Info,
                text: "application exit: keeping software mode so the applied lighting stays on"
                    .into(),
            });
            self.control.close();
            return StopOutcome::Kept {
                prior_mode: self.prior_mode,
            };
        }
        if let Err(e) = verify_child(self.control.as_mut()) {
            let error = format!("receiver identity unverified, refusing CLOSE/restore SET: {e}");
            self.log.push(ControlLogEntry {
                at: now,
                kind: ControlLogKind::Error,
                text: error.clone(),
            });
            self.control.close();
            return StopOutcome::Failed { prior_mode: self.prior_mode, error };
        }
        if self.lighting_open {
            if let Err(e) = self.try_close_lighting(now) {
                self.log.push(ControlLogEntry {
                    at: now,
                    kind: ControlLogKind::Error,
                    text: format!("closing lighting handle before restore failed: {e}"),
                });
            }
        }

        // Two reads must agree before skipping the restore: one stale queued
        // reply must not make the app leave the device in software mode.
        let current = match self.control.get_mode() {
            Ok(first) => match self.control.get_mode() {
                Ok(second) if second == first => {
                    self.last_mode = Some(first);
                    self.log.push(ControlLogEntry {
                        at: now,
                        kind: ControlLogKind::Read,
                        text: format!(
                            "GET mode before restore -> {first} (confirmed twice, prior {})",
                            self.prior_mode
                        ),
                    });
                    Some(first)
                }
                Ok(second) => {
                    self.log.push(ControlLogEntry {
                        at: now,
                        kind: ControlLogKind::Error,
                        text: format!(
                            "GET mode before restore disagreed ({first} then {second}); restoring prior {}",
                            self.prior_mode
                        ),
                    });
                    None
                }
                Err(e) => {
                    self.log.push(ControlLogEntry {
                        at: now,
                        kind: ControlLogKind::Error,
                        text: format!(
                            "GET mode before restore could not be confirmed after {first}: {e}; restoring prior {}",
                            self.prior_mode
                        ),
                    });
                    None
                }
            },
            Err(e) => {
                self.log.push(ControlLogEntry {
                    at: now,
                    kind: ControlLogKind::Error,
                    text: format!("GET mode before restore failed: {e}"),
                });
                None
            }
        };

        let outcome = if current == Some(self.prior_mode) {
            self.log.push(ControlLogEntry {
                at: now,
                kind: ControlLogKind::Verify,
                text: format!("mode already {}; no restore write needed", self.prior_mode),
            });
            StopOutcome::Restored {
                prior_mode: self.prior_mode,
                verified: true,
            }
        } else {
            let frame = mode_set_frame(self.device.transport, self.prior_mode);
            self.log.push(ControlLogEntry {
                at: now,
                kind: ControlLogKind::Write,
                text: format!(
                    "RESTORE SET mode {}: [{}]",
                    self.prior_mode,
                    hex(&frame)
                ),
            });
            self.mode_writes.push(frame);
            let set_result = self.control.set_mode(self.prior_mode);
            let readback = read_mode_after_set(self.control.as_mut(), self.prior_mode);
            match (&set_result, readback) {
                (Ok(()), Ok(mode)) => {
                    self.last_mode = Some(mode);
                    self.log.push(ControlLogEntry {
                        at: now,
                        kind: ControlLogKind::Verify,
                        text: format!(
                            "GET mode restore readback -> {mode} (expected {})",
                            self.prior_mode
                        ),
                    });
                    if mode == self.prior_mode {
                        StopOutcome::Restored {
                            prior_mode: self.prior_mode,
                            verified: true,
                        }
                    } else {
                        StopOutcome::Failed {
                            prior_mode: self.prior_mode,
                            error: format!("readback was {mode}"),
                        }
                    }
                }
                (Err(e), _) => StopOutcome::Failed {
                    prior_mode: self.prior_mode,
                    error: format!("SET failed: {e}"),
                },
                (Ok(()), Err(e)) => StopOutcome::Failed {
                    prior_mode: self.prior_mode,
                    error: format!("readback failed: {e}"),
                },
            }
        };
        self.control.close();
        outcome
    }
}

fn restore_mode(
    control: &mut Box<dyn ScimitarControl>,
    transport: Transport,
    mode: u8,
    at: Duration,
    log: &mut Vec<ControlLogEntry>,
) -> String {
    if let Err(e) = verify_child(control.as_mut()) {
        return format!("refused rollback SET: {e}");
    }
    let frame = mode_set_frame(transport, mode);
    log.push(ControlLogEntry {
        at,
        kind: ControlLogKind::Write,
        text: format!("rollback SET mode {mode}: [{}]", hex(&frame)),
    });
    match control.set_mode(mode) {
        Ok(()) => match read_mode_after_set(control.as_mut(), mode) {
            Ok(readback) => {
                log.push(ControlLogEntry {
                    at,
                    kind: ControlLogKind::Verify,
                    text: format!("rollback readback -> {readback} (expected {mode})"),
                });
                if readback == mode {
                    "verified".into()
                } else {
                    format!("readback {readback}, expected {mode}")
                }
            }
            Err(e) => format!("readback failed: {e}"),
        },
        Err(e) => format!("SET failed: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usb::{FakeScimitar, SetBehavior, UsbError};
    use std::sync::{Arc, Mutex};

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
            sysfs_dir: "/sys/test".into(),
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
    fn start_sets_software_mode_and_stop_restores_verified() {
        let shared = Arc::new(Mutex::new(FakeScimitar::new(Transport::Wired)));
        let mut session = ControlSession::start(
            device(Transport::Wired),
            Box::new(Shared(shared.clone())),
            Duration::ZERO,
            Duration::from_secs(10),
        )
        .unwrap();
        assert_eq!(shared.lock().unwrap().mode, 2);
        assert_eq!(session.prior_mode(), 1);
        let outcome = session.stop(Duration::from_secs(1), StopReason::User);
        assert_eq!(
            outcome,
            StopOutcome::Restored {
                prior_mode: 1,
                verified: true
            }
        );
        assert_eq!(shared.lock().unwrap().mode, 1);
        assert_eq!(session.mode_writes().len(), 2);
        assert_eq!(session.mode_writes()[0], mode_set_frame(Transport::Wired, 2));
        assert_eq!(session.mode_writes()[1], mode_set_frame(Transport::Wired, 1));
        assert!(shared.lock().unwrap().closed);
    }

    #[test]
    fn wireless_verifies_paired_pid_before_any_mode_write() {
        let shared = Arc::new(Mutex::new(FakeScimitar::new(Transport::Wireless)));
        shared.lock().unwrap().paired_pid = 0x1234;
        let err = ControlSession::start(
            device(Transport::Wireless),
            Box::new(Shared(shared.clone())),
            Duration::ZERO,
            Duration::from_secs(10),
        )
        .err()
        .expect("must refuse");
        assert!(err.message.contains("paired child PID mismatch"));
        assert!(shared.lock().unwrap().writes.is_empty());
        assert_eq!(shared.lock().unwrap().mode, 1);
    }

    #[test]
    fn timeout_restores_once() {
        let shared = Arc::new(Mutex::new(FakeScimitar::new(Transport::Wired)));
        let mut session = ControlSession::start(
            device(Transport::Wired),
            Box::new(Shared(shared.clone())),
            Duration::ZERO,
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(!session.expired(Duration::from_secs(4)));
        assert!(session.expired(Duration::from_secs(5)));
        let outcome = session.stop(Duration::from_secs(5), StopReason::Timeout);
        assert!(matches!(outcome, StopOutcome::Restored { .. }));
        assert_eq!(shared.lock().unwrap().mode, 1);
        assert_eq!(
            session.stop(Duration::from_secs(6), StopReason::Timeout),
            StopOutcome::AlreadyStopped
        );
        assert_eq!(session.mode_writes().len(), 2);
    }

    #[test]
    fn readback_mismatch_is_reported_and_restore_still_attempted() {
        let shared = Arc::new(Mutex::new(FakeScimitar::new(Transport::Wired)));
        shared
            .lock()
            .unwrap()
            .set_behaviors
            .push_back(SetBehavior::Ignore);
        let err = ControlSession::start(
            device(Transport::Wired),
            Box::new(Shared(shared.clone())),
            Duration::ZERO,
            Duration::from_secs(10),
        )
        .err()
        .expect("must fail verification");
        assert!(err.message.contains("readback was 1"));
        // rollback SET mode 1 was attempted
        assert_eq!(shared.lock().unwrap().mode, 1);
    }

    #[test]
    fn lighting_apply_uses_exact_frames_for_both_transports() {
        use crate::lighting::{self, Rgb};
        for transport in [Transport::Wired, Transport::Wireless] {
            let shared = Arc::new(Mutex::new(FakeScimitar::new(transport)));
            let mut session = ControlSession::start(
                device(transport),
                Box::new(Shared(shared.clone())),
                Duration::ZERO,
                Duration::from_secs(30),
            )
            .unwrap();
            let report = session
                .apply_lighting([Rgb::BABY_BLUE, Rgb::BABY_BLUE], Duration::from_secs(1))
                .unwrap();
            assert_eq!(report.zones, [Rgb::BABY_BLUE, Rgb::BABY_BLUE]);
            let expected = vec![
                lighting::frame(transport, &lighting::OPEN_PAYLOAD),
                lighting::frame(transport, &lighting::write_payload([Rgb::BABY_BLUE; 2])),
            ];
            assert_eq!(shared.lock().unwrap().frames, expected);
            assert_eq!(session.lighting_frames(), expected.as_slice());
            // The handle stays open so the device keeps showing the colour.
            assert!(session.lighting_handle_open());
            // Only the mode-2 SET from session start; no assignment write.
            assert_eq!(session.mode_writes(), [mode_set_frame(transport, 2)]);
            session.stop(Duration::from_secs(2), StopReason::User);
            assert!(!session.lighting_handle_open());
            let frames = shared.lock().unwrap().frames.clone();
            assert_eq!(frames.len(), 3, "open, write, close on stop: {frames:?}");
            assert_eq!(
                frames[2],
                lighting::frame(transport, &lighting::CLOSE_PAYLOAD)
            );
            assert_eq!(shared.lock().unwrap().mode, 1);
        }
    }

    #[test]
    fn lighting_open_without_status_refuses_colour_write() {
        use crate::lighting::Rgb;
        let shared = Arc::new(Mutex::new(FakeScimitar::new(Transport::Wired)));
        shared.lock().unwrap().responses.push_back(Vec::new());
        let mut session = ControlSession::start(
            device(Transport::Wired),
            Box::new(Shared(shared.clone())),
            Duration::ZERO,
            Duration::from_secs(30),
        )
        .unwrap();
        assert!(session
            .apply_lighting([Rgb::BABY_BLUE; 2], Duration::from_secs(1))
            .is_err());
        let frames = shared.lock().unwrap().frames.clone();
        assert_eq!(frames.len(), 2, "open + close, no write: {frames:?}");
        assert_eq!(frames[0][2], 0x0d);
        assert_eq!(frames[1][2], 0x05);
        session.stop(Duration::from_secs(2), StopReason::User);
    }

    #[test]
    fn lighting_handle_is_closed_on_timeout_after_failed_apply() {
        use crate::lighting::Rgb;
        let shared = Arc::new(Mutex::new(FakeScimitar::new(Transport::Wired)));
        {
            let mut fake = shared.lock().unwrap();
            // OPEN succeeds, WRITE gets an invalid empty reply, close fails once.
            let mut open_ack = vec![0u8; 64];
            open_ack[..3].copy_from_slice(&[0x00, 0x0d, 0x00]);
            fake.responses.push_back(open_ack);
            fake.responses.push_back(Vec::new());
            fake.fail_next_close = true;
        }
        let mut session = ControlSession::start(
            device(Transport::Wired),
            Box::new(Shared(shared.clone())),
            Duration::ZERO,
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(session
            .apply_lighting([Rgb::BABY_BLUE; 2], Duration::from_secs(1))
            .is_err());
        assert!(session.lighting_handle_open());
        let outcome = session.stop(Duration::from_secs(5), StopReason::Timeout);
        assert!(matches!(outcome, StopOutcome::Restored { .. }));
        assert!(!session.lighting_handle_open());
        assert_eq!(shared.lock().unwrap().mode, 1);
        let frames = shared.lock().unwrap().frames.clone();
        assert_eq!(frames.last().unwrap()[2], 0x05, "retry close: {frames:?}");
    }

    #[test]
    fn stale_mode_readback_is_reread_without_an_extra_write() {
        let shared = Arc::new(Mutex::new(FakeScimitar::new(Transport::Wired)));
        {
            let mut fake = shared.lock().unwrap();
            // prior mode, stale readback, fresh readback
            fake.mode_reads.extend([1, 1, 2]);
        }
        let mut session = ControlSession::start(
            device(Transport::Wired),
            Box::new(Shared(shared.clone())),
            Duration::ZERO,
            Duration::from_secs(10),
        )
        .unwrap();
        assert_eq!(session.prior_mode(), 1);
        assert_eq!(shared.lock().unwrap().mode, 2);
        assert_eq!(session.mode_writes(), [mode_set_frame(Transport::Wired, 2)]);
        session.stop(Duration::from_secs(1), StopReason::User);
    }

    #[test]
    fn unstable_prior_mode_refuses_to_start() {
        let shared = Arc::new(Mutex::new(FakeScimitar::new(Transport::Wired)));
        shared.lock().unwrap().mode_reads.extend([1, 2]);
        let err = ControlSession::start(
            device(Transport::Wired),
            Box::new(Shared(shared.clone())),
            Duration::ZERO,
            Duration::from_secs(10),
        )
        .err()
        .expect("must refuse an unstable mode reading");
        assert!(err.message.contains("unstable GET mode replies"), "{}", err.message);
        assert!(shared.lock().unwrap().writes.is_empty());
    }

    #[test]
    fn disagreeing_stop_reads_still_restore_prior_mode() {
        let shared = Arc::new(Mutex::new(FakeScimitar::with_mode(
            Transport::Wireless,
            2,
        )));
        let mut session = ControlSession::start(
            device(Transport::Wireless),
            Box::new(Shared(shared.clone())),
            Duration::ZERO,
            Duration::from_secs(10),
        )
        .unwrap();
        assert!(session.mode_writes().is_empty());
        // First read matches the prior mode; the second disagrees. Skipping
        // the restore on the first read would risk leaving software mode.
        shared.lock().unwrap().mode_reads.extend([2, 1]);
        let outcome = session.stop(Duration::from_secs(1), StopReason::User);
        assert_eq!(
            session.mode_writes(),
            [mode_set_frame(Transport::Wireless, 2)]
        );
        assert!(matches!(
            outcome,
            StopOutcome::Restored {
                prior_mode: 2,
                verified: true
            }
        ));
    }

    #[test]
    fn heartbeat_is_bounded_to_the_interval_and_only_while_active() {
        let shared = Arc::new(Mutex::new(FakeScimitar::new(Transport::Wired)));
        let mut session = ControlSession::start(
            device(Transport::Wired),
            Box::new(Shared(shared.clone())),
            Duration::ZERO,
            Duration::from_secs(120),
        )
        .unwrap();
        let writes = shared.lock().unwrap().writes.len();
        assert_eq!(session.heartbeat(Duration::from_secs(11)), None);
        assert_eq!(shared.lock().unwrap().writes.len(), writes, "not due yet");
        assert_eq!(
            session.heartbeat(Duration::from_secs(12)),
            Some(HeartbeatOutcome::Kept)
        );
        assert_eq!(shared.lock().unwrap().writes.len(), writes + 1);
        assert_eq!(session.heartbeat(Duration::from_secs(23)), None);
        assert_eq!(
            session.heartbeat(Duration::from_secs(24)),
            Some(HeartbeatOutcome::Kept)
        );
        session.stop(Duration::from_secs(25), StopReason::User);
        let after_stop = shared.lock().unwrap().writes.len();
        assert_eq!(session.heartbeat(Duration::from_secs(36)), None);
        assert_eq!(
            shared.lock().unwrap().writes.len(),
            after_stop,
            "no heartbeat after stop"
        );
    }

    #[test]
    fn heartbeat_restores_lost_mode_and_reapplies_last_colours() {
        use crate::lighting::{self, Rgb};
        let shared = Arc::new(Mutex::new(FakeScimitar::new(Transport::Wired)));
        let mut session = ControlSession::start(
            device(Transport::Wired),
            Box::new(Shared(shared.clone())),
            Duration::ZERO,
            Duration::from_secs(120),
        )
        .unwrap();
        let zones = [Rgb::new(1, 2, 3), Rgb::new(4, 5, 6)];
        session
            .apply_lighting(zones, Duration::from_secs(1))
            .unwrap();
        assert!(session.lighting_handle_open());
        let frames_before = shared.lock().unwrap().frames.len();
        // The device silently drops software mode.
        shared.lock().unwrap().mode = 1;

        assert_eq!(
            session.heartbeat(Duration::from_secs(12)),
            Some(HeartbeatOutcome::Recovered)
        );
        assert_eq!(shared.lock().unwrap().mode, 2);
        let frames = shared.lock().unwrap().frames.clone();
        assert_eq!(frames.len(), frames_before + 3, "{frames:?}");
        assert_eq!(frames[frames_before][2], 0x05, "stale handle closed");
        assert_eq!(frames[frames_before + 1][2], 0x0d, "handle reopened");
        assert_eq!(
            frames[frames_before + 2],
            lighting::frame(Transport::Wired, &lighting::write_payload(zones)),
            "same logo and side colours rewritten"
        );
        assert!(session.lighting_handle_open());
    }

    #[test]
    fn healthy_heartbeat_does_not_touch_lighting() {
        use crate::lighting::Rgb;
        let shared = Arc::new(Mutex::new(FakeScimitar::new(Transport::Wired)));
        let mut session = ControlSession::start(
            device(Transport::Wired),
            Box::new(Shared(shared.clone())),
            Duration::ZERO,
            Duration::from_secs(120),
        )
        .unwrap();
        session
            .apply_lighting([Rgb::BABY_BLUE; 2], Duration::from_secs(1))
            .unwrap();
        let frames = shared.lock().unwrap().frames.len();
        assert_eq!(
            session.heartbeat(Duration::from_secs(12)),
            Some(HeartbeatOutcome::Kept)
        );
        assert_eq!(shared.lock().unwrap().frames.len(), frames, "no extra RGB writes");
        assert!(session.lighting_handle_open());
    }

    #[test]
    fn heartbeat_refuses_wrong_child_pid_before_any_set() {
        let shared = Arc::new(Mutex::new(FakeScimitar::new(Transport::Wireless)));
        let mut session = ControlSession::start(
            device(Transport::Wireless),
            Box::new(Shared(shared.clone())),
            Duration::ZERO,
            Duration::from_secs(120),
        )
        .unwrap();
        shared.lock().unwrap().paired_pid = 0x1234;
        let writes = shared.lock().unwrap().writes.len();
        let mode_writes = session.mode_writes().len();
        match session.heartbeat(Duration::from_secs(12)) {
            Some(HeartbeatOutcome::Failed(message)) => {
                assert!(message.contains("refused"), "{message}");
                assert!(message.contains("1bdb"), "{message}");
            }
            other => panic!("expected refusal, got {other:?}"),
        }
        assert_eq!(shared.lock().unwrap().writes.len(), writes, "no SET sent");
        assert_eq!(session.mode_writes().len(), mode_writes);
        assert!(!session.mode_healthy());
    }

    #[test]
    fn heartbeat_failure_backs_off_and_recovers() {
        let shared = Arc::new(Mutex::new(FakeScimitar::new(Transport::Wired)));
        let mut session = ControlSession::start(
            device(Transport::Wired),
            Box::new(Shared(shared.clone())),
            Duration::ZERO,
            Duration::from_secs(120),
        )
        .unwrap();
        shared
            .lock()
            .unwrap()
            .set_behaviors
            .push_back(SetBehavior::Fail);
        assert!(matches!(
            session.heartbeat(Duration::from_secs(12)),
            Some(HeartbeatOutcome::Failed(_))
        ));
        assert!(!session.mode_healthy());
        // Backoff: one failure means the next attempt is 24 s later.
        assert_eq!(session.heartbeat(Duration::from_secs(35)), None);
        assert_eq!(
            session.heartbeat(Duration::from_secs(36)),
            Some(HeartbeatOutcome::Kept)
        );
        assert!(session.mode_healthy());
    }

    #[test]
    fn lighting_status_does_not_claim_a_close() {
        use crate::lighting::Rgb;
        let report = LightingReport {
            zones: [Rgb::BABY_BLUE; 2],
            open_status: vec![0x00, 0x0d, 0x00],
            write_status: vec![0x00, 0x06, 0x00],
        };
        let summary = report.status_summary();
        assert!(summary.contains("kept open"), "{summary}");
        assert!(!summary.contains("CLOSE acknowledged"), "{summary}");
    }

    #[test]
    fn prior_mode_two_is_preserved_without_start_write() {
        let shared = Arc::new(Mutex::new(FakeScimitar::with_mode(Transport::Wired, 2)));
        let mut session = ControlSession::start(
            device(Transport::Wired),
            Box::new(Shared(shared.clone())),
            Duration::ZERO,
            Duration::from_secs(10),
        )
        .unwrap();
        assert!(session.mode_writes().is_empty());
        let outcome = session.stop(Duration::from_secs(1), StopReason::Shutdown);
        assert_eq!(
            outcome,
            StopOutcome::Restored {
                prior_mode: 2,
                verified: true
            }
        );
        assert_eq!(shared.lock().unwrap().mode, 2);
    }
}
