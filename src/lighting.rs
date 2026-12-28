//! Volatile two-zone lighting protocol.
//!
//! Verified layout for the Scimitar lighting resource:
//! - two zones: logo and side buttons;
//! - four LED channels in total, with a planar 12-byte RGB payload
//!   (R plane, G plane, B plane; each plane has four channels);
//! - logo uses channel offsets `[0, 4, 8]`, side buttons `[1, 5, 9]`;
//! - open handle 0 / resource 1: `0d 00 01`;
//! - write: `06 00 0c 00 00 00` + 12 planar bytes;
//! - close: `05 01 00`;
//! - every command is framed as `[00, target] + payload`, target `08` wired
//!   and `09` for the verified wireless child, padded to 65 bytes.
//!
//! Only the volatile lighting resource is used. There is no onboard-profile
//! save, no assignment write and no automatic lighting write.

use crate::input::Transport;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

pub const ZONE_COUNT: usize = 2;
pub const ZONE_LOGO: usize = 0;
pub const ZONE_SIDE: usize = 1;
pub const LED_CHANNELS: usize = 4;
pub const PLANAR_LEN: usize = LED_CHANNELS * 3;

/// Offsets inside the 12-byte planar payload for each zone's R, G and B.
pub const ZONE_CHANNEL_OFFSETS: [[usize; 3]; ZONE_COUNT] = [[0, 4, 8], [1, 5, 9]];

pub const OPEN_PAYLOAD: [u8; 3] = [0x0d, 0x00, 0x01];
pub const CLOSE_PAYLOAD: [u8; 3] = [0x05, 0x01, 0x00];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const BABY_BLUE: Rgb = Rgb {
        r: 0x89,
        g: 0xcf,
        b: 0xf0,
    };

    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    pub const fn to_array(self) -> [u8; 3] {
        [self.r, self.g, self.b]
    }

    pub const fn from_array(value: [u8; 3]) -> Self {
        Self::new(value[0], value[1], value[2])
    }

    pub fn hex(self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    pub fn parse_hex(text: &str) -> Result<Self, LightingError> {
        let text = text.trim().trim_start_matches('#');
        if text.len() != 6 || !text.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(LightingError(format!(
                "expected 6 hex digits (e.g. #89cff0), got '{text}'"
            )));
        }
        let r = u8::from_str_radix(&text[0..2], 16).map_err(|e| LightingError(e.to_string()))?;
        let g = u8::from_str_radix(&text[2..4], 16).map_err(|e| LightingError(e.to_string()))?;
        let b = u8::from_str_radix(&text[4..6], 16).map_err(|e| LightingError(e.to_string()))?;
        Ok(Rgb::new(r, g, b))
    }
}

impl Default for Rgb {
    fn default() -> Self {
        Rgb::BABY_BLUE
    }
}

impl Serialize for Rgb {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.hex())
    }
}

impl<'de> Deserialize<'de> for Rgb {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Rgb::parse_hex(&text).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LightingRequest {
    pub logo: Rgb,
    pub side: Rgb,
}

impl Default for LightingRequest {
    fn default() -> Self {
        Self {
            logo: Rgb::BABY_BLUE,
            side: Rgb::BABY_BLUE,
        }
    }
}

impl LightingRequest {
    pub fn zones(self) -> [Rgb; ZONE_COUNT] {
        [self.logo, self.side]
    }

    pub fn from_zones(zones: [Rgb; ZONE_COUNT]) -> Self {
        Self {
            logo: zones[ZONE_LOGO],
            side: zones[ZONE_SIDE],
        }
    }

    pub fn zone_name(zone: usize) -> &'static str {
        match zone {
            ZONE_LOGO => "Logo",
            ZONE_SIDE => "Side buttons",
            _ => "?",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LightingError(pub String);

impl fmt::Display for LightingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LightingError {}

/// Planar 12-byte payload: R plane (4 channels), G plane, B plane.
pub fn planar_payload(zones: [Rgb; ZONE_COUNT]) -> [u8; PLANAR_LEN] {
    let mut out = [0u8; PLANAR_LEN];
    for (zone, color) in zones.iter().enumerate() {
        let [r, g, b] = ZONE_CHANNEL_OFFSETS[zone];
        out[r] = color.r;
        out[g] = color.g;
        out[b] = color.b;
    }
    out
}

/// Full write payload: `06 00 0c 00 00 00` + planar bytes.
pub fn write_payload(zones: [Rgb; ZONE_COUNT]) -> Vec<u8> {
    let mut out = vec![0x06, 0x00, 0x0c, 0x00, 0x00, 0x00];
    out.extend_from_slice(&planar_payload(zones));
    out
}

/// `[00, target] + payload`, unpadded. The transport pads to 65 bytes.
pub fn frame(transport: Transport, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0x00, transport.protocol_target()];
    out.extend_from_slice(payload);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baby_blue_planar_matches_verified_payload() {
        let both = [Rgb::BABY_BLUE, Rgb::BABY_BLUE];
        assert_eq!(
            planar_payload(both),
            [0x89, 0x89, 0x00, 0x00, 0xcf, 0xcf, 0x00, 0x00, 0xf0, 0xf0, 0x00, 0x00]
        );
        assert_eq!(
            write_payload(both),
            vec![
                0x06, 0x00, 0x0c, 0x00, 0x00, 0x00, 0x89, 0x89, 0x00, 0x00, 0xcf, 0xcf, 0x00, 0x00,
                0xf0, 0xf0, 0x00, 0x00
            ]
        );
    }

    #[test]
    fn zone_offsets_are_exact() {
        let zones = [Rgb::new(1, 2, 3), Rgb::new(4, 5, 6)];
        let planar = planar_payload(zones);
        assert_eq!(planar, [1, 4, 0, 0, 2, 5, 0, 0, 3, 6, 0, 0]);
    }

    #[test]
    fn frames_use_transport_target() {
        assert_eq!(
            frame(Transport::Wired, &OPEN_PAYLOAD),
            vec![0x00, 0x08, 0x0d, 0x00, 0x01]
        );
        assert_eq!(
            frame(Transport::Wireless, &CLOSE_PAYLOAD),
            vec![0x00, 0x09, 0x05, 0x01, 0x00]
        );
    }

    #[test]
    fn hex_parser() {
        assert_eq!(Rgb::parse_hex("#89cff0").unwrap(), Rgb::BABY_BLUE);
        assert_eq!(Rgb::parse_hex("89CFF0").unwrap(), Rgb::BABY_BLUE);
        assert!(Rgb::parse_hex("#12345").is_err());
        assert!(Rgb::parse_hex("#gggggg").is_err());
        let json = serde_json::to_string(&LightingRequest::default()).unwrap();
        assert!(json.contains("#89cff0"));
        let back: LightingRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, LightingRequest::default());
    }
}
