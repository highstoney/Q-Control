//! Minimal uinput keyboard backend.
//!
//! This is the only place in the application that opens `/dev/uinput`, and it is
//! only constructed when the user explicitly enables key output. It creates a
//! virtual keyboard with exactly the whitelisted keycodes from [`crate::keymap`].
//! There is no mouse/REL device, no grabbing and no generic keyboard capture.

use crate::keymap::all_keys;
use crate::output::{KeySink, OutputError};
use std::fs::{File, OpenOptions};
use std::mem::size_of;
use std::os::fd::{AsRawFd, RawFd};
use std::os::raw::{c_char, c_int, c_ulong};
use std::time::Duration;

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const SYN_REPORT: u16 = 0;
const BUS_USB: u16 = 0x03;

const IOC_WRITE: u32 = 1;

const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> c_ulong {
    ((dir << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | nr as u32) as c_ulong
}

const UI_DEV_CREATE: c_ulong = ioc(0, b'U', 1, 0);
const UI_DEV_DESTROY: c_ulong = ioc(0, b'U', 2, 0);
const UI_DEV_SETUP: c_ulong = ioc(IOC_WRITE, b'U', 3, size_of::<UinputSetup>());
const UI_SET_EVBIT: c_ulong = ioc(IOC_WRITE, b'U', 100, size_of::<c_int>());
const UI_SET_KEYBIT: c_ulong = ioc(IOC_WRITE, b'U', 101, size_of::<c_int>());

#[repr(C)]
#[derive(Clone, Copy)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [c_char; 80],
    ff_effects_max: u32,
}

#[repr(C)]
struct InputEvent {
    time: libc::timeval,
    type_: u16,
    code: u16,
    value: i32,
}

fn ioctl_int(fd: RawFd, request: c_ulong, value: c_int) -> Result<(), OutputError> {
    let rc = unsafe { libc::ioctl(fd, request, value) };
    if rc < 0 {
        Err(OutputError::new(format!(
            "uinput ioctl 0x{request:x} failed: {}",
            std::io::Error::last_os_error()
        )))
    } else {
        Ok(())
    }
}

/// Virtual keyboard created through uinput.
pub struct UinputKeyboard {
    file: File,
    created: bool,
}

impl UinputKeyboard {
    /// Open `/dev/uinput` and create the virtual keyboard.
    ///
    /// Only called from an explicit user toggle. Requires write access to
    /// `/dev/uinput`; the application never installs permissions or runs as root.
    pub fn open() -> Result<Self, OutputError> {
        let file = OpenOptions::new()
            .write(true)
            .open("/dev/uinput")
            .map_err(|e| {
                OutputError::new(format!(
                    "cannot open /dev/uinput: {e} (needs a narrow udev rule or group access; see README)"
                ))
            })?;
        let fd = file.as_raw_fd();

        ioctl_int(fd, UI_SET_EVBIT, EV_KEY as c_int)?;
        for key in all_keys() {
            ioctl_int(fd, UI_SET_KEYBIT, key.keycode() as c_int)?;
        }

        let mut setup: UinputSetup = unsafe { std::mem::zeroed() };
        setup.id = InputId {
            bustype: BUS_USB,
            // Neutral IDs: this virtual keyboard must not impersonate the mouse.
            vendor: 0x1209,
            product: 0x0001,
            version: 1,
        };
        let name = b"Q Control virtual keyboard";
        for (dst, src) in setup.name.iter_mut().zip(name.iter().copied()) {
            *dst = src as c_char;
        }
        let rc = unsafe { libc::ioctl(fd, UI_DEV_SETUP, &mut setup) };
        if rc < 0 {
            return Err(OutputError::new(format!(
                "uinput UI_DEV_SETUP failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        let rc = unsafe { libc::ioctl(fd, UI_DEV_CREATE) };
        if rc < 0 {
            return Err(OutputError::new(format!(
                "uinput UI_DEV_CREATE failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        // Give the input core a moment to register the device before the first
        // event. This happens only on an explicit Enable action.
        std::thread::sleep(Duration::from_millis(100));
        Ok(Self {
            file,
            created: true,
        })
    }

    fn emit(&mut self, type_: u16, code: u16, value: i32) -> Result<(), OutputError> {
        let event = InputEvent {
            time: libc::timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
            type_,
            code,
            value,
        };
        let bytes = unsafe {
            std::slice::from_raw_parts(
                &event as *const InputEvent as *const u8,
                size_of::<InputEvent>(),
            )
        };
        use std::io::Write;
        self.file.write_all(bytes)?;
        Ok(())
    }

    fn key(&mut self, code: u16, value: i32) -> Result<(), OutputError> {
        self.emit(EV_KEY, code, value)?;
        self.emit(EV_SYN, SYN_REPORT, 0)?;
        Ok(())
    }
}

impl KeySink for UinputKeyboard {
    fn press(&mut self, keycode: u16) -> Result<(), OutputError> {
        self.key(keycode, 1)
    }

    fn release(&mut self, keycode: u16) -> Result<(), OutputError> {
        self.key(keycode, 0)
    }
}

impl Drop for UinputKeyboard {
    fn drop(&mut self) {
        if self.created {
            unsafe {
                libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY);
            }
            self.created = false;
        }
    }
}
