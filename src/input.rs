//! Side-button report decoding and a debounced/deduplicated button state machine.
//!
//! Verified report shape for interface 2:
//! - wired header `00 02`, wireless header `01 02` (wireless `01 01` is a
//!   status report and is ignored);
//! - a little-endian u32 at bytes 2..6;
//! - B1..B12 are bits 5..16 of that u32.
//!
//! This module never opens a device and never touches the real mouse or a
//! generic keyboard. It only turns already-read reports into press/release
//! edges for the twelve side buttons.

use crate::{CONTROL_COUNT, DPI_CONTROL};
use std::time::Duration;

const WIRED_HEADER: [u8; 2] = [0x00, 0x02];
const WIRELESS_HEADER: [u8; 2] = [0x01, 0x02];
const WIRELESS_STATUS_HEADER: [u8; 2] = [0x01, 0x01];
const SIDE_BIT_OFFSET: u32 = 5;
const SIDE_MASK: u32 = 0x0fff;
/// The DPI button is raw word bit 3 (`0x08`), alternating back to 0 on release.
const DPI_BIT: u32 = 0x08;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Transport {
    Wired,
    Wireless,
}

impl Transport {
    pub fn label(self) -> &'static str {
        match self {
            Transport::Wired => "Wired",
            Transport::Wireless => "Wireless",
        }
    }

    /// Bragi protocol target byte used in packet payloads. This is NOT a
    /// physical USB endpoint address.
    pub fn protocol_target(self) -> u8 {
        match self {
            Transport::Wired => 0x08,
            Transport::Wireless => 0x09,
        }
    }

    pub fn expected_header(self) -> [u8; 2] {
        match self {
            Transport::Wired => WIRED_HEADER,
            Transport::Wireless => WIRELESS_HEADER,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportKind {
    /// Valid report; 13 control bits (B1..B12 plus the DPI button).
    Controls(u16),
    /// Wireless connection-status report (`01 01`), intentionally ignored.
    WirelessStatus,
    /// Header does not match the selected transport (stale or foreign report).
    WrongHeader { expected: [u8; 2], got: [u8; 2] },
    /// Shorter than the six bytes needed for the side mask.
    TooShort,
}

pub fn side_mask_word(report: &[u8]) -> Option<u32> {
    if report.len() < 6 {
        return None;
    }
    Some(u32::from_le_bytes([
        report[2], report[3], report[4], report[5],
    ]))
}

pub fn side_bits(word: u32) -> u16 {
    ((word >> SIDE_BIT_OFFSET) & SIDE_MASK) as u16
}

/// Combine the twelve side bits and the DPI bit into one 13-bit control mask.
pub fn controls_from_word(word: u32) -> u16 {
    let mut mask = side_bits(word);
    if word & DPI_BIT != 0 {
        mask |= 1 << DPI_CONTROL;
    }
    mask
}

/// Inverse of [`controls_from_word`], used by tests and the self-test.
pub fn word_from_controls(mask: u16) -> u32 {
    let sides = ((mask & SIDE_MASK as u16) as u32) << SIDE_BIT_OFFSET;
    let dpi = if mask & (1 << DPI_CONTROL) != 0 {
        DPI_BIT
    } else {
        0
    };
    sides | dpi
}

pub fn decode_report(report: &[u8], transport: Transport) -> ReportKind {
    if report.len() < 6 {
        return ReportKind::TooShort;
    }
    let header = [report[0], report[1]];
    if transport == Transport::Wireless && header == WIRELESS_STATUS_HEADER {
        return ReportKind::WirelessStatus;
    }
    let expected = transport.expected_header();
    if header != expected {
        return ReportKind::WrongHeader {
            expected,
            got: header,
        };
    }
    let word = side_mask_word(report).expect("length checked");
    ReportKind::Controls(controls_from_word(word))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideEvent {
    Press(u8),
    Release(u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecoderStats {
    pub accepted_reports: u64,
    pub ignored_reports: u64,
    pub wrong_header_reports: u64,
    pub short_reports: u64,
    pub presses: u64,
    pub releases: u64,
    pub disconnects: u64,
    pub last_header: Option<[u8; 2]>,
    pub last_mask: Option<u16>,
}

/// Debounced side-button state.
///
/// A new mask must remain unchanged for `debounce` before it is committed.
/// Duplicate reports are free. On disconnect every held button is released
/// immediately (no debounce) so no key can stay stuck.
#[derive(Clone, Debug)]
pub struct SideDecoder {
    transport: Transport,
    debounce: Duration,
    held: u16,
    pending_release: u16,
    release_since: Option<Duration>,
    stats: DecoderStats,
    generation: u64,
}

impl SideDecoder {
    pub fn new(transport: Transport, debounce: Duration) -> Self {
        Self {
            transport,
            debounce,
            held: 0,
            pending_release: 0,
            release_since: None,
            stats: DecoderStats::default(),
            generation: 0,
        }
    }

    pub fn transport(&self) -> Transport {
        self.transport
    }

    pub fn connect(&mut self, transport: Transport) {
        self.transport = transport;
        self.held = 0;
        self.pending_release = 0;
        self.release_since = None;
        self.generation = self.generation.wrapping_add(1);
        self.stats.last_header = None;
        self.stats.last_mask = None;
    }

    pub fn held_mask(&self) -> u16 {
        self.held
    }

    pub fn is_held(&self, button: usize) -> bool {
        button < CONTROL_COUNT && self.held & (1 << button) != 0
    }

    pub fn stats(&self) -> DecoderStats {
        self.stats
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Feed one raw report. Returns only committed edges.
    pub fn ingest(&mut self, report: &[u8], now: Duration) -> Vec<SideEvent> {
        self.stats.last_header = report.get(0..2).map(|h| [h[0], h[1]]);
        match decode_report(report, self.transport) {
            ReportKind::Controls(mask) => {
                self.stats.accepted_reports += 1;
                self.stats.last_mask = Some(mask);
                self.offer_mask(mask, now)
            }
            ReportKind::WirelessStatus => {
                self.stats.ignored_reports += 1;
                Vec::new()
            }
            ReportKind::WrongHeader { .. } => {
                self.stats.wrong_header_reports += 1;
                Vec::new()
            }
            ReportKind::TooShort => {
                self.stats.short_reports += 1;
                Vec::new()
            }
        }
    }

    /// Leading-edge debounce: presses are emitted immediately (a rapid tap is
    /// never lost), releases are delayed by the debounce window and cancelled
    /// if the button bounces back down. Disconnect releases immediately.
    fn offer_mask(&mut self, mask: u16, now: Duration) -> Vec<SideEvent> {
        // A re-press cancels a pending release for that button.
        self.pending_release &= !mask;
        if self.pending_release == 0 {
            self.release_since = None;
        }

        let pressed = mask & !self.held;
        let released = self.held & !mask;
        let newly_released = released & !self.pending_release;

        let mut events = Vec::new();
        for button in 0..CONTROL_COUNT {
            let bit = 1u16 << button;
            if pressed & bit != 0 {
                events.push(SideEvent::Press(button as u8));
                self.stats.presses += 1;
            }
        }
        self.held |= pressed;

        if newly_released != 0 {
            self.pending_release |= newly_released;
            self.release_since = Some(now);
        }
        if self.debounce.is_zero() {
            events.extend(self.take_pending_releases());
        }
        events
    }

    fn take_pending_releases(&mut self) -> Vec<SideEvent> {
        let release = std::mem::take(&mut self.pending_release);
        self.release_since = None;
        let mut events = Vec::new();
        for button in 0..CONTROL_COUNT {
            if release & (1 << button) != 0 {
                events.push(SideEvent::Release(button as u8));
                self.stats.releases += 1;
            }
        }
        self.held &= !release;
        events
    }

    /// Commit pending releases once they have survived the debounce window.
    pub fn tick(&mut self, now: Duration) -> Vec<SideEvent> {
        let due = self.pending_release != 0
            && self
                .release_since
                .map(|since| now.saturating_sub(since) >= self.debounce)
                .unwrap_or(false);
        if due {
            self.take_pending_releases()
        } else {
            Vec::new()
        }
    }

    /// Device loss: release everything immediately and discard pending state.
    pub fn disconnect(&mut self) -> Vec<SideEvent> {
        let mut events = Vec::new();
        for button in 0..CONTROL_COUNT {
            if self.held & (1 << button) != 0 {
                events.push(SideEvent::Release(button as u8));
                self.stats.releases += 1;
            }
        }
        self.held = 0;
        self.pending_release = 0;
        self.release_since = None;
        self.generation = self.generation.wrapping_add(1);
        self.stats.disconnects += 1;
        self.stats.last_mask = None;
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(header: [u8; 2], mask: u16) -> Vec<u8> {
        let word = word_from_controls(mask);
        let mut v = vec![header[0], header[1]];
        v.extend_from_slice(&word.to_le_bytes());
        v.push(0xaa); // trailing vendor bytes are ignored
        v
    }

    #[test]
    fn all_thirteen_controls_both_transports() {
        for transport in [Transport::Wired, Transport::Wireless] {
            let mut dec = SideDecoder::new(transport, Duration::ZERO);
            for button in 0..CONTROL_COUNT {
                let events = dec.ingest(&report(transport.expected_header(), 1 << button), Duration::ZERO);
                assert_eq!(events, vec![SideEvent::Press(button as u8)]);
                let events = dec.ingest(&report(transport.expected_header(), 0), Duration::ZERO);
                assert_eq!(events, vec![SideEvent::Release(button as u8)]);
            }
        }
    }

    #[test]
    fn dpi_button_bit3_both_transports_and_no_collision_with_b4() {
        for transport in [Transport::Wired, Transport::Wireless] {
            let mut dec = SideDecoder::new(transport, Duration::ZERO);
            let dpi = 1u16 << DPI_CONTROL;
            assert_eq!(
                dec.ingest(&report(transport.expected_header(), dpi), Duration::ZERO),
                vec![SideEvent::Press(DPI_CONTROL as u8)]
            );
            assert_eq!(
                dec.ingest(&report(transport.expected_header(), 0), Duration::ZERO),
                vec![SideEvent::Release(DPI_CONTROL as u8)]
            );

            // B4 is side bit 3 (raw word bit 8); DPI is raw word bit 3 (0x08).
            let both = (1u16 << 3) | dpi;
            assert_eq!(
                dec.ingest(&report(transport.expected_header(), both), Duration::ZERO),
                vec![SideEvent::Press(3), SideEvent::Press(DPI_CONTROL as u8)]
            );
            assert_eq!(
                dec.ingest(&report(transport.expected_header(), 0), Duration::ZERO),
                vec![SideEvent::Release(3), SideEvent::Release(DPI_CONTROL as u8)]
            );
        }
    }

    #[test]
    fn header_rules_and_stale_reports() {
        let mut wired = SideDecoder::new(Transport::Wired, Duration::ZERO);
        assert!(wired.ingest(&report([0x01, 0x02], 0x0fff), Duration::ZERO).is_empty());
        assert!(wired.ingest(&report([0x00, 0x02], 0x0fff), Duration::ZERO).len() == 12);
        assert_eq!(wired.stats().wrong_header_reports, 1);

        let mut wireless = SideDecoder::new(Transport::Wireless, Duration::ZERO);
        assert!(wireless.ingest(&report([0x01, 0x01], 0x0fff), Duration::ZERO).is_empty());
        assert_eq!(wireless.stats().ignored_reports, 1);
        assert!(wireless.ingest(&report([0x00, 0x02], 0x0fff), Duration::ZERO).is_empty());
        assert_eq!(wireless.stats().wrong_header_reports, 1);
    }

    #[test]
    fn debounce_and_dedup() {
        let mut dec = SideDecoder::new(Transport::Wired, Duration::from_millis(10));
        let r1 = report([0x00, 0x02], 0b1);
        // Press is leading-edge: a rapid tap is never lost.
        assert_eq!(dec.ingest(&r1, Duration::ZERO), vec![SideEvent::Press(0)]);
        assert!(dec.ingest(&r1, Duration::from_millis(3)).is_empty()); // dedup
        let r0 = report([0x00, 0x02], 0);
        assert!(dec.ingest(&r0, Duration::from_millis(12)).is_empty());
        assert!(dec.tick(Duration::from_millis(21)).is_empty());
        assert_eq!(dec.tick(Duration::from_millis(22)), vec![SideEvent::Release(0)]);

        // A bounce back down cancels the pending release.
        assert_eq!(
            dec.ingest(&r1, Duration::from_millis(30)),
            vec![SideEvent::Press(0)]
        );
        assert!(dec.ingest(&r0, Duration::from_millis(32)).is_empty());
        assert!(dec.ingest(&r1, Duration::from_millis(34)).is_empty());
        assert!(dec.tick(Duration::from_millis(60)).is_empty());
        assert_eq!(dec.held_mask(), 1);
    }

    #[test]
    fn disconnect_releases_held_immediately() {
        let mut dec = SideDecoder::new(Transport::Wireless, Duration::from_millis(50));
        dec.ingest(&report([0x01, 0x02], 0b101), Duration::ZERO);
        dec.tick(Duration::from_millis(50));
        assert_eq!(dec.held_mask(), 0b101);
        let released = dec.disconnect();
        assert_eq!(released, vec![SideEvent::Release(0), SideEvent::Release(2)]);
        assert_eq!(dec.held_mask(), 0);
        assert!(dec.disconnect().is_empty());
    }

    #[test]
    fn press_is_kept_then_released_on_disconnect() {
        let mut dec = SideDecoder::new(Transport::Wired, Duration::from_millis(20));
        assert_eq!(
            dec.ingest(&report([0x00, 0x02], 0b1), Duration::ZERO),
            vec![SideEvent::Press(0)]
        );
        assert_eq!(dec.disconnect(), vec![SideEvent::Release(0)]);
        assert!(dec.tick(Duration::from_millis(100)).is_empty());
    }
}
