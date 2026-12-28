# Installing Q-Control on Linux

This initial release is distributed as source code, not a prebuilt package.
It currently targets the Scimitar RGB Elite Wireless (wired and paired
Slipstream receiver).

## Prerequisites

- A Linux graphical desktop, Wayland or X11.
- Rust 1.95 or newer and Cargo, obtainable from https://rustup.rs/.
- A C linker and development tools. On Debian/Ubuntu/Kubuntu:
  `sudo apt install build-essential desktop-file-utils git`
- A working OpenGL driver and system libraries for your desktop. Rust crate
  dependencies are fetched on the first build.
- Optional: PipeWire's PulseAudio compatibility layer or PulseAudio and
  `pactl` for application microphone actions; `notify-send` for notifications.

## Build and install

```bash
git clone https://github.com/highstoney/Q-Control.git
cd Q-Control
./install.sh
```

Run as your normal user. The installer builds, runs an offline self-test,
installs into `~/.local/bin`, creates desktop entries and enables autostart.
It does not install system permissions. It also creates a separate Q-Control
DEV launcher for testing with independent settings; do not run both against
the same physical device.

## Device permissions

Check Settings → Diagnostics first. If access is denied, a system administrator
can install narrow device rules after reviewing them. The following example
uses logind's active-seat access tag. Desktop distributions vary, and the
rules may need adjustment to match their sysfs attributes:

For the standard USB hidraw device hierarchy, the following two-stage rules
first identify the vendor/product on a USB parent, then match the interface
on its own parent. Save as a local rule such as
`/etc/udev/rules.d/70-q-control.rules`:

```udev
SUBSYSTEM=="hidraw", ATTRS{idVendor}=="1b1c", ATTRS{idProduct}=="1bdb", ENV{Q_CONTROL_SUPPORTED}="1"
SUBSYSTEM=="hidraw", ATTRS{idVendor}=="1b1c", ATTRS{idProduct}=="1bdc", ENV{Q_CONTROL_SUPPORTED}="1"
SUBSYSTEM=="hidraw", ENV{Q_CONTROL_SUPPORTED}=="1", ATTRS{bInterfaceNumber}=="01", TAG+="uaccess"
SUBSYSTEM=="hidraw", ENV{Q_CONTROL_SUPPORTED}=="1", ATTRS{bInterfaceNumber}=="02", TAG+="uaccess"
```

Key output additionally requires
access to `/dev/uinput`, which allows synthetic keyboard input. Only grant it
to a trusted local user. A system administrator can configure a dedicated
input group or active-seat udev rule for the device. Do **not** make all
hidraw or input devices globally writable. Do not run Q-Control as root.

After installing appropriate rules, reload udev with
`sudo udevadm control --reload-rules` and reconnect the mouse. If needed,
load uinput with `sudo modprobe uinput`.

## Verify and update

```bash
~/.local/bin/q-control --version
~/.local/bin/q-control --selftest
~/.local/bin/q-control --detect-once
```

To update the source, review the new changes, pull them and re-run
`./install.sh`. Quit the old instance normally before starting the new one.
Your profiles are not overwritten. Update in the tray rebuilds trusted local
source, not a remote update feed.

## Troubleshooting

- Device absent: wake the mouse and check cable/receiver and access permissions.
- Paired child mismatch: re-pair the supported mouse, or use its cable. Do not
  remove the identity check.
- Control busy: quit other hardware managers, including Q-Control DEV.
- Lighting: side buttons share an RGB zone; individual colors are used for
  temporary feedback, not permanent individually lit keys.
- After an interrupted mode session: replug the device or use Stop/restore.
