<div align="center">
  <img src="assets/q-control.svg" width="120" alt="Q-Control icon">

# Q-Control

**Make your Corsair Scimitar feel at home on Linux.**

A native, open-source mouse configurator built with Rust and egui.
</div>

Q-Control is an unofficial Linux utility for the Corsair Scimitar Elite Wireless.
It focuses on easy everyday button mapping, profiles, and RGB feedback without
requiring Windows or iCUE.

## Features

- Twelve configurable side buttons and an optional DPI button mapping.
- Up to twelve named shortcut groups, each with its own side-zone color.
- Temporary layers, profiles, key combinations, shortcuts, and macros.
- Searchable action picker, media controls, application launch actions, and
  app-specific microphone controls for Discord and ChatGPT (where supported).
- Interactive lighting preview, independent logo and shared side-zone colors,
  plus temporary per-button color feedback on the shared side zone. Individual
  side LEDs are not independently controlled by Q-Control.
- Automatic wired/wireless detection, reconnect and saved-profile restoration.
- Tray controls: Open, Update (rebuild locally), Restart, Quit.
- In-app Library/manual and a three-second hold requirement for session actions
  such as sleep, lock, reboot, and power off.
- Local profiles, no account, cloud service, or subscription required.

## Hardware support

| Device | USB ID | Status |
| --- | --- | --- |
| Corsair Scimitar RGB Elite Wireless, USB cable | `1b1c:1bdb` | Tested on the developer's hardware |
| Corsair Slipstream receiver, paired with that mouse | `1b1c:1bdc` | Tested on the developer's hardware |
| Other models | — | Not supported / not verified |

This is an early source release. It has been exercised on Linux/KDE and tested
with mock backends; other distributions and desktops may need additional setup.
No unsupported device IDs or mismatched paired-device identities are accepted.

## Installation

See [INSTALL.md](INSTALL.md) for prerequisites, permissions, and troubleshooting.

```bash
git clone https://github.com/highstoney/Q-Control.git
cd Q-Control
./install.sh
```

Run the installer as your **normal desktop user**, not root. The first build
may need internet access to download crates. Once installed, open Q-Control
from the application menu. The installer enables tray autostart at login.
The app can run with detection disabled using `q-control --no-detect`.

## Getting started

1. Plug in or wake your Scimitar. Verify the device status.
2. Select a side button and pick an action.
3. Choose or add a group, and configure its lighting.
4. Save an Advanced color override and preview the shared side zone.
5. Your settings are saved locally; the app can stay running in the tray.

## Safety and privacy

Q-Control speaks to the supported USB/HID interfaces and verifies the paired
child before changing the control mode. Lighting changes use volatile
resources, not firmware flashing. The app attempts to restore the previous
mode when exiting and releases held keys when switching contexts. A crash or
power loss may require a replug. Uinput access permits synthetic input and
should only be granted deliberately. Session actions require a physical
three-second hold; never test these with unsaved work.

Profiles and logs remain on your machine, normally under
`~/.config/q-control/` and `~/.local/state/q-control/`. Review diagnostic
logs before sharing them in a public issue. Do not post personal mappings,
USB serial numbers, or private paths. Q-Control is not affiliated with,
endorsed by, or sponsored by Corsair. Corsair and Scimitar are their
respective owners' trademarks.

## Development

```bash
cargo test --locked
cargo build --release --locked
./target/release/q-control --selftest
```

Use `--no-detect` when developing the UI without hardware access. See
[the installation guide](INSTALL.md) for dependency and permission details.
The tray Update action builds the locally installed source; it does not
automatically download code from the internet.

Feedback, bug reports and contributions are welcome. Include your
distribution, desktop environment, Q-Control version, and a sanitized
description of your device and reproduction steps.

## License

Q-Control's original source and icon are available under the [MIT License](LICENSE).
Third-party dependencies and embedded fonts retain their own licenses; see
[THIRD_PARTY.md](THIRD_PARTY.md).
