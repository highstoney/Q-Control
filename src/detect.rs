//! Read-only sysfs detection of the Scimitar and the Slipstream receiver.
//!
//! Matching is based on exact VID:PID, the canonical USB device ancestor, USB
//! interface 01 for control and interface 02 for side-button reports, and a
//! unique hidraw node for each of those interfaces. Wired is preferred when
//! both transports are present.
//!
//! The Bragi protocol target byte (0x08 wired, 0x09 wireless) is a packet
//! payload address, **not** a physical USB endpoint address. Physical USB
//! endpoint metadata is informational only and is never a selection gate.
//!
//! The paired child PID is confirmed at runtime by the control session
//! (property 0x12, expected `1bdb`) before any mode SET. Detection itself only
//! reads sysfs and stats paths; it never opens a device.

use crate::input::Transport;
use crate::usb::{CORSAIR_VID, SCIMITAR_PID, SLIPSTREAM_PID};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbMatch {
    pub transport: Transport,
    /// Canonical USB device directory (resolved ancestor).
    pub sysfs_dir: PathBuf,
    pub vid: u16,
    pub pid: u16,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
    pub serial: Option<String>,
    pub bus: u8,
    pub devnum: u8,
    pub control_interface: u8,
    /// Bragi packet target byte, not a USB endpoint.
    pub protocol_target: u8,
    /// Physical USB endpoint addresses on interface 1, informational only.
    pub control_usb_endpoints: Vec<u8>,
    pub control_hidraw: Option<PathBuf>,
    pub side_hidraw: Option<PathBuf>,
}

impl UsbMatch {
    pub fn vid_pid(&self) -> String {
        format!("{:04x}:{:04x}", self.vid, self.pid)
    }

    pub fn display_name(&self) -> String {
        self.product
            .clone()
            .unwrap_or_else(|| format!("Corsair device {}", self.vid_pid()))
    }

    /// Identity that matters for keeping a control session alive.
    pub fn same_physical(&self, other: &Self) -> bool {
        self.transport == other.transport
            && self.sysfs_dir == other.sysfs_dir
            && self.bus == other.bus
            && self.devnum == other.devnum
    }

    pub fn identity(&self) -> String {
        format!(
            "{} {} bus {:03} dev {:03}",
            self.transport.label(),
            self.sysfs_dir.display(),
            self.bus,
            self.devnum
        )
    }
}

#[derive(Clone, Debug, Default)]
pub struct Detection {
    pub wired: Option<UsbMatch>,
    pub wireless: Option<UsbMatch>,
    pub selected: Option<UsbMatch>,
    pub raw: Vec<String>,
    pub notes: Vec<String>,
}

impl Detection {
    fn finish(&mut self) {
        self.selected = self.wired.clone().or_else(|| self.wireless.clone());
        if self.wired.is_some() && self.wireless.is_some() {
            self.notes
                .push("Both wired and wireless are present; wired is preferred.".into());
        }
    }

    pub fn selected_transport(&self) -> Option<Transport> {
        self.selected.as_ref().map(|d| d.transport)
    }

    pub fn summary(&self) -> String {
        match &self.selected {
            Some(device) => format!(
                "{} - {} ({})",
                device.transport.label(),
                device.display_name(),
                device.vid_pid()
            ),
            None => "No Scimitar detected".to_string(),
        }
    }
}

fn read_trim(path: PathBuf) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn read_hex_u16(path: PathBuf) -> Option<u16> {
    let text = read_trim(path)?;
    let text = text.trim_start_matches("0x");
    u16::from_str_radix(text, 16).ok()
}

fn read_hex_u8(path: PathBuf) -> Option<u8> {
    let text = read_trim(path)?;
    let text = text.trim_start_matches("0x");
    u8::from_str_radix(text, 16).ok()
}

fn read_dec_u8(path: PathBuf) -> Option<u8> {
    read_trim(path)?.parse().ok()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathStatus {
    pub path: PathBuf,
    pub exists: bool,
    pub mode: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
}

impl PathStatus {
    pub fn describe(&self) -> String {
        if !self.exists {
            return "missing".into();
        }
        let mode = self.mode.unwrap_or(0) & 0o777;
        format!(
            "mode {:04o} uid {} gid {}",
            mode,
            self.uid.unwrap_or(0),
            self.gid.unwrap_or(0)
        )
    }
}

/// Stat a path (no open). Used to show permission facts in the UI.
pub fn path_status(path: impl Into<PathBuf>) -> PathStatus {
    let path = path.into();
    match fs::metadata(&path) {
        Ok(meta) => PathStatus {
            exists: true,
            mode: Some(meta.mode()),
            uid: Some(meta.uid()),
            gid: Some(meta.gid()),
            path,
        },
        Err(_) => PathStatus {
            path,
            exists: false,
            mode: None,
            uid: None,
            gid: None,
        },
    }
}

/// USB interface directories (`bInterfaceNumber` is hexadecimal in sysfs).
fn interface_dirs(device_dir: &Path) -> Vec<(u8, PathBuf)> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(device_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if let Some(number) = read_hex_u8(path.join("bInterfaceNumber")) {
            out.push((number, path));
        }
    }
    out.sort_by_key(|(number, _)| *number);
    out
}

fn endpoint_addresses(interface_dir: &Path) -> Vec<u8> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(interface_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("ep_") || !path.is_dir() {
            continue;
        }
        if let Some(address) = read_hex_u8(path.join("bEndpointAddress")) {
            out.push(address);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

fn format_endpoints(endpoints: &[u8]) -> String {
    if endpoints.is_empty() {
        "none".into()
    } else {
        endpoints
            .iter()
            .map(|e| format!("{e:02x}"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Every `/dev/hidrawN` node whose canonical HID ancestry reaches this USB
/// device and the given interface number.
fn find_hidraws(
    sysfs_root: &Path,
    usb_device_dir: &Path,
    interface_number: u8,
) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let class_dir = sysfs_root.join("class/hidraw");
    let Ok(entries) = fs::read_dir(&class_dir) else {
        return found;
    };
    let Ok(usb_canonical) = usb_device_dir.canonicalize() else {
        return found;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("hidraw") {
            continue;
        }
        let Ok(device) = entry.path().join("device").canonicalize() else {
            continue;
        };
        if !device.starts_with(&usb_canonical) {
            continue;
        }
        let mut current = device.as_path();
        while let Some(parent) = current.parent() {
            if let Some(number) = read_hex_u8(parent.join("bInterfaceNumber")) {
                if number == interface_number {
                    found.push(PathBuf::from("/dev").join(&*name));
                }
                break;
            }
            if parent == usb_canonical {
                break;
            }
            current = parent;
        }
    }
    found.sort();
    found.dedup();
    found
}

fn unique_hidraw(
    nodes: Vec<PathBuf>,
    interface_label: &str,
    transport: Transport,
    notes: &mut Vec<String>,
) -> Option<PathBuf> {
    match nodes.len() {
        1 => nodes.into_iter().next(),
        0 => {
            notes.push(format!(
                "{}: {interface_label} has no hidraw node",
                transport.label()
            ));
            None
        }
        count => {
            notes.push(format!(
                "{}: {interface_label} has {count} hidraw nodes ({}); refusing to guess",
                transport.label(),
                nodes
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            None
        }
    }
}

fn inspect_device(
    device_dir: &Path,
    transport: Transport,
    sysfs_root: &Path,
    raw: &mut Vec<String>,
    notes: &mut Vec<String>,
) -> Option<UsbMatch> {
    let vid = read_hex_u16(device_dir.join("idVendor"))?;
    let pid = read_hex_u16(device_dir.join("idProduct"))?;
    let bus = read_dec_u8(device_dir.join("busnum")).unwrap_or(0);
    let devnum = read_dec_u8(device_dir.join("devnum")).unwrap_or(0);
    let canonical_dir = device_dir
        .canonicalize()
        .unwrap_or_else(|_| device_dir.to_path_buf());

    let interfaces = interface_dirs(device_dir);
    let control = interfaces.iter().find(|(number, _)| *number == 1);
    let side = interfaces.iter().find(|(number, _)| *number == 2);
    let mut usable = true;

    let mut control_usb_endpoints = Vec::new();
    if let Some((_, dir)) = control {
        control_usb_endpoints = endpoint_addresses(dir);
    } else {
        notes.push(format!(
            "{} at {}: no USB control interface 01",
            transport.label(),
            canonical_dir.display()
        ));
        usable = false;
    }
    if side.is_none() {
        notes.push(format!(
            "{} at {}: no USB interface 02 for side-button reports",
            transport.label(),
            canonical_dir.display()
        ));
        usable = false;
    }

    let protocol_target = transport.protocol_target();
    if let Some((_, dir)) = control {
        if !control_usb_endpoints.contains(&protocol_target) {
            // Informational only. The Bragi target is a payload address; real
            // USB endpoint addresses are unrelated (e.g. 04/84 on the receiver).
            notes.push(format!(
                "{}: Bragi target 0x{protocol_target:02x} is not a physical USB endpoint (interface 01 endpoints: {}); informational only",
                transport.label(),
                format_endpoints(&control_usb_endpoints)
            ));
        }
        let _ = dir;
    }

    let control_hidraw = unique_hidraw(
        find_hidraws(sysfs_root, &canonical_dir, 1),
        "control interface 01",
        transport,
        notes,
    );
    let side_hidraw = unique_hidraw(
        find_hidraws(sysfs_root, &canonical_dir, 2),
        "interface 02",
        transport,
        notes,
    );
    if control_hidraw.is_none() || side_hidraw.is_none() {
        usable = false;
    }

    let manufacturer = read_trim(device_dir.join("manufacturer"));
    let product = read_trim(device_dir.join("product"));
    let serial = read_trim(device_dir.join("serial"));
    raw.push(format!(
        "{} {:04x}:{:04x} at {} (bus {:03} dev {:03}); control sysfs iface {}; side sysfs iface {}; Bragi target 0x{:02x} (payload address, not USB endpoint); USB endpoints [{}] (informational); control hidraw {}; side hidraw {}",
        transport.label(),
        vid,
        pid,
        canonical_dir.display(),
        bus,
        devnum,
        control
            .map(|(_, p)| p.display().to_string())
            .unwrap_or_else(|| "missing".into()),
        side.map(|(_, p)| p.display().to_string())
            .unwrap_or_else(|| "missing".into()),
        protocol_target,
        format_endpoints(&control_usb_endpoints),
        control_hidraw
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "none".into()),
        side_hidraw
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "none".into()),
    ));

    if !usable {
        return None;
    }
    Some(UsbMatch {
        transport,
        sysfs_dir: canonical_dir,
        vid,
        pid,
        manufacturer,
        product,
        serial,
        bus,
        devnum,
        control_interface: 1,
        protocol_target,
        control_usb_endpoints,
        control_hidraw,
        side_hidraw,
    })
}

/// Scan a sysfs root (`/sys` in production, a temporary tree in tests).
pub fn detect(sysfs_root: &Path) -> Detection {
    let mut detection = Detection::default();
    let usb_root = sysfs_root.join("bus/usb/devices");
    let entries = match fs::read_dir(&usb_root) {
        Ok(entries) => entries,
        Err(e) => {
            detection
                .notes
                .push(format!("cannot read {}: {e}", usb_root.display()));
            detection.finish();
            return detection;
        }
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("idVendor").is_file() && p.join("idProduct").is_file())
        .collect();
    dirs.sort();
    for dir in dirs {
        let Some(vid) = read_hex_u16(dir.join("idVendor")) else {
            continue;
        };
        let Some(pid) = read_hex_u16(dir.join("idProduct")) else {
            continue;
        };
        if vid != CORSAIR_VID {
            continue;
        }
        // Recognize older wired siblings without ever opening or issuing the
        // Elite Wireless Bragi commands to incompatible hardware.
        let legacy = match pid {
            0x1b1e => Some("Scimitar RGB"),
            0x1b3e => Some("Scimitar PRO RGB"),
            0x1b8b => Some("Scimitar RGB ELITE"),
            0x1be3 => Some("Scimitar RGB ELITE (revised wired)"),
            0x2b22 => Some("Scimitar ELITE WIRELESS SE (cable)"),
            0x2b00 => Some("Scimitar ELITE WIRELESS SE receiver"),
            _ => None,
        };
        if let Some(model) = legacy {
            detection.raw.push(format!("{model} ({vid:04x}:{pid:04x}) recognized; diagnostic only"));
            detection.notes.push(format!("{model} needs a separate verified control backend. No USB control session was opened for this device."));
            if pid==0x1b8b {detection.notes.push("For the exact 1b8b model, see LEGACY-CKB.md and --legacy-ckb-status; experimental external daemon input only, separate from Bragi.".into());}
            continue;
        }
        match pid {
            SCIMITAR_PID if detection.wired.is_none() => {
                detection.wired = inspect_device(
                    &dir,
                    Transport::Wired,
                    sysfs_root,
                    &mut detection.raw,
                    &mut detection.notes,
                );
            }
            SLIPSTREAM_PID if detection.wireless.is_none() => {
                detection.wireless = inspect_device(
                    &dir,
                    Transport::Wireless,
                    sysfs_root,
                    &mut detection.raw,
                    &mut detection.notes,
                );
            }
            _ => {}
        }
    }
    if detection.raw.is_empty() {
        detection.raw.push(format!(
            "No exact match for {:04x}:{:04x} or {:04x}:{:04x} under {}",
            CORSAIR_VID,
            SCIMITAR_PID,
            CORSAIR_VID,
            SLIPSTREAM_PID,
            usb_root.display()
        ));
    }
    detection.finish();
    detection
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Tree {
        _dir: tempfile::TempDir,
        root: PathBuf,
    }

    impl Tree {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("sys");
            fs::create_dir_all(root.join("bus/usb/devices")).unwrap();
            fs::create_dir_all(root.join("class/hidraw")).unwrap();
            Self { _dir: dir, root }
        }

        fn device(&self, name: &str, vid: &str, pid: &str, bus: u8, dev: u8) -> PathBuf {
            let dir = self.root.join("bus/usb/devices").join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("idVendor"), vid).unwrap();
            fs::write(dir.join("idProduct"), pid).unwrap();
            fs::write(dir.join("busnum"), bus.to_string()).unwrap();
            fs::write(dir.join("devnum"), dev.to_string()).unwrap();
            fs::write(dir.join("product"), "Corsair test device").unwrap();
            fs::write(dir.join("serial"), "SECRET-SERIAL").unwrap();
            dir
        }

        fn interface(&self, device: &Path, number: u8, endpoints: &[u8]) -> PathBuf {
            let name = device.file_name().unwrap().to_string_lossy();
            let dir = device.join(format!("{name}:1.{number}"));
            fs::create_dir_all(&dir).unwrap();
            // sysfs bInterfaceNumber is hexadecimal, e.g. 01 or 0a.
            fs::write(dir.join("bInterfaceNumber"), format!("{number:02x}")).unwrap();
            for ep in endpoints {
                let ep_dir = dir.join(format!("ep_{ep:02x}"));
                fs::create_dir_all(&ep_dir).unwrap();
                fs::write(ep_dir.join("bEndpointAddress"), format!("{ep:02x}")).unwrap();
            }
            dir
        }

        fn hidraw(&self, name: &str, interface_dir: &Path) {
            let target = interface_dir
                .join("0003:1B1C:1BDB.0001")
                .join("hidraw")
                .join(name);
            fs::create_dir_all(&target).unwrap();
            let link = self.root.join("class/hidraw").join(name).join("device");
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(&target, &link).unwrap();
        }
    }

    fn setup_wireless(tree: &Tree, endpoints: &[u8]) -> PathBuf {
        let dev = tree.device("1-9", "1b1c", "1bdc", 1, 9);
        let iface1 = tree.interface(&dev, 1, endpoints);
        let iface2 = tree.interface(&dev, 2, &[0x85]);
        tree.hidraw("hidraw6", &iface1);
        tree.hidraw("hidraw7", &iface2);
        dev
    }

    #[test]
    fn wireless_with_physical_endpoints_04_84_is_detected() {
        let tree = Tree::new();
        setup_wireless(&tree, &[0x04, 0x84]);
        let detection = detect(&tree.root);
        let wireless = detection.wireless.expect("wireless must be detected");
        assert_eq!(wireless.transport, Transport::Wireless);
        assert_eq!(wireless.protocol_target, 0x09);
        assert_eq!(wireless.control_usb_endpoints, vec![0x04, 0x84]);
        assert_eq!(wireless.control_hidraw, Some(PathBuf::from("/dev/hidraw6")));
        assert_eq!(wireless.side_hidraw, Some(PathBuf::from("/dev/hidraw7")));
        assert_eq!(detection.selected.unwrap().transport, Transport::Wireless);
        // No serial in the raw enumeration line.
        assert!(detection
            .raw
            .iter()
            .all(|line| !line.contains("SECRET-SERIAL")));
    }

    #[test]
    fn wired_with_different_endpoints_is_detected_and_preferred() {
        let tree = Tree::new();
        let wired = tree.device("1-3", "1b1c", "1bdb", 1, 7);
        let w1 = tree.interface(&wired, 1, &[0x02, 0x82]);
        let w2 = tree.interface(&wired, 2, &[0x83]);
        tree.hidraw("hidraw4", &w1);
        tree.hidraw("hidraw5", &w2);
        setup_wireless(&tree, &[0x04, 0x84]);

        let detection = detect(&tree.root);
        let wired = detection.wired.expect("wired");
        assert_eq!(wired.protocol_target, 0x08);
        assert_eq!(wired.control_usb_endpoints, vec![0x02, 0x82]);
        assert!(detection.wireless.is_some());
        assert_eq!(detection.selected.unwrap().transport, Transport::Wired);
        assert!(detection.notes.iter().any(|n| n.contains("wired is preferred")));
    }

    #[test]
    fn endpoint_metadata_is_informational_only() {
        let tree = Tree::new();
        setup_wireless(&tree, &[0x04, 0x84]);
        let detection = detect(&tree.root);
        assert!(detection.wireless.is_some());
        assert!(detection
            .notes
            .iter()
            .any(|n| n.contains("not a physical USB endpoint") && n.contains("informational only")));
    }

    #[test]
    fn missing_side_interface_is_not_selected() {
        let tree = Tree::new();
        let dev = tree.device("1-3", "1b1c", "1bdb", 1, 7);
        let iface1 = tree.interface(&dev, 1, &[0x02, 0x82]);
        tree.hidraw("hidraw4", &iface1);
        let detection = detect(&tree.root);
        assert!(detection.wired.is_none());
        assert!(detection.selected.is_none());
        assert!(detection
            .notes
            .iter()
            .any(|n| n.contains("no USB interface 02")));
    }

    #[test]
    fn multiple_hidraw_nodes_are_ambiguous() {
        let tree = Tree::new();
        let dev = tree.device("1-3", "1b1c", "1bdb", 1, 7);
        let iface1 = tree.interface(&dev, 1, &[0x02, 0x82]);
        let iface2 = tree.interface(&dev, 2, &[0x83]);
        tree.hidraw("hidraw4", &iface1);
        tree.hidraw("hidraw8", &iface1);
        tree.hidraw("hidraw5", &iface2);
        let detection = detect(&tree.root);
        assert!(detection.wired.is_none());
        assert!(detection
            .notes
            .iter()
            .any(|n| n.contains("2 hidraw nodes") && n.contains("refusing to guess")));
    }

    #[test]
    fn legacy_scimitars_are_recognized_but_never_selected_for_bragi_writes() {
        let tree = Tree::new();
        for (i,pid) in ["1b1e","1b3e","1b8b","1be3","2b22","2b00"].into_iter().enumerate() {
            let device=tree.device(&format!("1-{}",i+1),"1b1c",pid,1,(i+1) as u8);
            let one=tree.interface(&device,1,&[0x01,0x81]);
            let two=tree.interface(&device,2,&[0x82]);
            tree.hidraw(&format!("hidraw{}",i*2),&one);
            tree.hidraw(&format!("hidraw{}",i*2+1),&two);
        }
        let d=detect(&tree.root);
        assert!(d.selected.is_none());
        assert_eq!(d.raw.len(),6);
        assert!(d.raw.iter().all(|line|line.contains("recognized; diagnostic only") && !line.contains("SECRET-SERIAL")));
        assert_eq!(d.notes.iter().filter(|line|line.contains("separate verified control backend")).count(),6);
        assert!(d.notes.iter().any(|line|line.contains("--legacy-ckb-status")));
    }

    #[test]
    fn interface_number_is_parsed_as_hex() {
        let tree = Tree::new();
        let dev = tree.device("1-3", "1b1c", "1bdb", 1, 7);
        tree.interface(&dev, 1, &[0x02, 0x82]);
        tree.interface(&dev, 2, &[0x83]);
        tree.interface(&dev, 10, &[0x84]);
        let dirs = interface_dirs(&dev);
        assert!(dirs.iter().any(|(number, _)| *number == 10));
    }
}
