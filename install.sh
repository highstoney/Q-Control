#!/usr/bin/env bash
# Build from this directory and update the current user's KDE launcher.
set -euo pipefail

if (( EUID == 0 )); then
    echo "Run this as your normal desktop user." >&2
    exit 1
fi

# A fresh laptop has no Rust toolchain and no crate cache yet. Fail with
# instructions instead of a raw "command not found" halfway through.
if ! command -v cargo >/dev/null 2>&1; then
    echo "Rust (cargo) is not installed, and Q Control needs Rust >= 1.95." >&2
    echo "Install it with:" >&2
    echo "  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh" >&2
    echo "Then reopen your terminal and run ./install.sh again." >&2
    echo "On Debian/Ubuntu/Kubuntu you can instead run:" >&2
    echo "  sudo apt install cargo rustc" >&2
    echo "(that distro Rust may be older than 1.95 - rustup above is safer)." >&2
    exit 1
fi

cd -P -- "$(dirname -- "${BASH_SOURCE[0]}")"
bin="$HOME/.local/bin"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
apps="$data/applications"
icons="$data/icons/hicolor"
autostart="${XDG_CONFIG_HOME:-$HOME/.config}/autostart"

# Desktop Exec lines use their own quoting and field codes.
case "$bin$PWD" in
    *['"$`%\']*|*$'\n'*|*$'\r'*)
        echo "The home or project path contains a special desktop Exec character." >&2
        exit 1 ;;
esac

# Keep the embedded window icon in sync when the SVG has been edited.
# Optional: a fresh machine may not have python3/GdkPixbuf, and the shipped
# PNG is fine to keep, so this must never abort the install.
if [[ assets/q-control.svg -nt assets/q-control.png ]]; then
    if command -v python3 >/dev/null 2>&1 && python3 -c 'import gi' 2>/dev/null; then
        python3 - <<'PY' || echo "warning: could not regenerate the icon PNG; keeping the shipped one" >&2
import gi
gi.require_version("GdkPixbuf", "2.0")
from gi.repository import GdkPixbuf
icon = GdkPixbuf.Pixbuf.new_from_file_at_scale("assets/q-control.svg", 256, 256, True)
icon.savev("assets/q-control.png", "png", [], [])
PY
    else
        echo "warning: SVG icon is newer than the PNG and python3/GdkPixbuf is unavailable; keeping the shipped PNG" >&2
    fi
fi

# Offline first (fast, and works with no network once crates are cached),
# then online: a fresh laptop has an empty ~/.cargo cache, so --offline
# alone would fail there before compiling anything.
if ! cargo build --locked --offline --release --bin q-control --target-dir target; then
    echo "Offline build unavailable (empty crate cache on a fresh machine?); retrying online..." >&2
    if ! cargo build --locked --release --bin q-control --target-dir target; then
        echo "Build failed. On Debian/Ubuntu/Kubuntu please make sure these are installed:" >&2
        echo "  sudo apt install build-essential desktop-file-utils" >&2
        echo "and that 'rustc --version' reports >= 1.95, then run ./install.sh again." >&2
        exit 1
    fi
fi
target/release/q-control --selftest

mkdir -p "$bin" "$apps" "$icons/scalable/apps" "$icons/256x256/apps" "$autostart"
stage=$(mktemp -d "$bin/.q-control.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT

cat > "$stage/q-control.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Q Control
GenericName=Mouse Configurator
Comment=Map buttons and adjust lighting on your Corsair Scimitar
Exec="$bin/q-control"
Icon=q-control
Terminal=false
Categories=Utility;
Keywords=Corsair;Scimitar;mouse;buttons;DPI;RGB;lighting;profiles;
StartupNotify=true
StartupWMClass=q-control
Actions=Source;

[Desktop Action Source]
Name=Open Source Folder
Icon=folder
Exec=xdg-open "$PWD"
EOF

cat > "$stage/q-control-autostart.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Q Control
Comment=Start Q Control hidden in the system tray and connect to the mouse with the desktop session
Exec="$bin/q-control" --tray --start-hidden
Icon=q-control
Terminal=false
X-GNOME-Autostart-enabled=true
EOF

if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "$stage/q-control.desktop"
    desktop-file-validate "$stage/q-control-autostart.desktop"
fi
install -m 755 target/release/q-control "$stage/q-control"
install -m 644 assets/q-control.svg "$icons/scalable/apps/"
install -m 644 assets/q-control.png "$icons/256x256/apps/"
# Rename the new file into place so an open window keeps its running build.
mv -fT "$stage/q-control" "$bin/q-control"

# Dev copy: the same binary under another name. The entry point reads
# argv[0], so `q-dev` runs the dev channel with its own settings, lock and log.
ln -sfT q-control "$bin/q-dev"
cat > "$stage/q-dev.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Q Control DEV
GenericName=Mouse Configurator (dev)
Comment=Development copy of Q Control with separate settings from the stable app
Exec="$bin/q-dev"
Icon=q-control
Terminal=false
Categories=Utility;
Keywords=Corsair;Scimitar;mouse;buttons;DPI;RGB;lighting;profiles;dev;
StartupNotify=true
StartupWMClass=q-dev
EOF
if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "$stage/q-dev.desktop"
fi
install -m 644 "$stage/q-dev.desktop" "$apps/"
install -m 644 "$stage/q-control.desktop" "$apps/"
install -m 644 "$stage/q-control-autostart.desktop" "$autostart/q-control.desktop"

# Private update config: the tray Update action rebuilds offline from this
# trusted local project folder. Recorded per channel next to the profiles;
# the app itself never hardcodes a home/project path. (Backslashes are
# JSON-escaped; quotes and other specials were rejected above.)
config_home="${XDG_CONFIG_HOME:-$HOME/.config}"
escaped_pwd=$(printf '%s' "$PWD" | sed 's/\\/\\\\/g')
for channel in q-control q-dev; do
    mkdir -p "$config_home/$channel"
    printf '{"source_dir": "%s"}\n' "$escaped_pwd" > "$config_home/$channel/update.json"
done

# Cache rebuilders are desktop-specific (KDE/GNOME/minimal) and optional;
# the launcher entries are already in place without them.
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -qtf "$icons" || true
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$apps" || true
command -v kbuildsycoca6 >/dev/null 2>&1 && kbuildsycoca6 || true
echo "Installed $bin/q-control (and desktop autostart). Press Meta and search for Q Control."
echo "First run on a new machine: if the app says a device path is not permitted,"
echo "see 'Permissions' in README.md - the installer never changes system permissions."
