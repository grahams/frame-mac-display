#!/bin/bash
# Install Frame Display on the Steam Frame (user-local; nothing outside $HOME).
#   ./packaging/frame/install.sh              build (if needed) and install
#   ./packaging/frame/install.sh --uninstall  remove it (keeps your saved screen layout)
#   ./packaging/frame/install.sh --uninstall --purge   ...and the layout too
# It then starts with SteamVR; the dashboard's "+" menu entry "Frame Display" closes/reopens it.
set -euo pipefail
repo="$(cd "$(dirname "$0")/../.." && pwd)"
data="$HOME/.local/share/frame-mac-display"
bin="$data/bin/frame-display"
apps="$HOME/.local/share/applications"
icons="$HOME/.local/share/icons/hicolor"
unit_dir="$HOME/.config/systemd/user"
unit=frame-display.service
# The user's own systemd, even from a shell without a session bus set.
export XDG_RUNTIME_DIR="/run/user/$(id -u)"
export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
say() { printf '\033[1m==> %s\033[0m\n' "$*"; }

if [[ "${1:-}" == "--uninstall" ]]; then
    say "Removing Frame Display"
    systemctl --user disable --now "$unit" 2>/dev/null || true
    rm -f "$unit_dir/$unit" "$apps/frame-display.desktop"
    for size in 48 128 256 512; do rm -f "$icons/${size}x${size}/apps/frame-display.png"; done
    systemctl --user daemon-reload
    rm -rf "$data"
    [[ "${2:-}" == "--purge" ]] && rm -rf "$HOME/.config/frame-mac-display"
    say "Done."
    exit 0
fi

[[ "$(uname -m)" == aarch64 ]] || { echo "This installs the Steam Frame side (aarch64 Linux)."; exit 1; }

# A prebuilt binary next to this script (release tarball), else build from source.
if [[ -x "$repo/frame-display" ]]; then
    src="$repo/frame-display"
else
    say "Building (release)"
    cargo="$(command -v cargo || echo "$HOME/.cargo/bin/cargo")"
    [[ -x "$cargo" ]] || { echo "Rust is needed to build: https://rustup.rs"; exit 1; }
    (cd "$repo" && "$cargo" build --release -p frame-display)
    src="$repo/target/release/frame-display"
fi

say "Program"
was_running=false
systemctl --user is-active --quiet "$unit" && { was_running=true; systemctl --user stop "$unit"; }
install -Dm755 "$src" "$bin.tmp" && mv "$bin.tmp" "$bin"

say "SteamVR dashboard entry (+ > Frame Display) and icons"
icon="$repo/packaging/icon/icon_1024.png"
py="$(command -v python3)"
for size in 48 128 256 512; do
    mkdir -p "$icons/${size}x${size}/apps"
    "$py" - "$icon" "$icons/${size}x${size}/apps/frame-display.png" "$size" <<'PY' 2>/dev/null \
        || install -Dm644 "$repo/packaging/icon/frame-display.png" "$icons/${size}x${size}/apps/frame-display.png"
import sys
from PIL import Image
Image.open(sys.argv[1]).resize((int(sys.argv[3]),) * 2, Image.LANCZOS).save(sys.argv[2])
PY
done
mkdir -p "$apps"
sed "s|@BINARY@|$bin|" "$repo/packaging/frame/frame-display.desktop" > "$apps/frame-display.desktop.tmp"
chmod 644 "$apps/frame-display.desktop.tmp"; mv "$apps/frame-display.desktop.tmp" "$apps/frame-display.desktop"
command -v update-desktop-database >/dev/null && update-desktop-database "$apps" || true
command -v gtk-update-icon-cache >/dev/null && [[ -f "$icons/index.theme" ]] && gtk-update-icon-cache -q "$icons" || true

say "Steam library artwork"
# drawn by packaging/icon/make_steam_art.py (committed, so no Pillow needed here)
mkdir -p "$data/steam-art"
install -m644 "$repo"/packaging/icon/steam/*.png "$data/steam-art/"
install -m644 "$repo/packaging/frame/steam_shortcut.py" "$data/steam_shortcut.py"

say "Service (started from the dashboard entry; runs outside Steam)"
mkdir -p "$unit_dir"
sed "s|@BINARY@|$bin|" "$repo/packaging/frame/$unit" > "$unit_dir/$unit"
systemctl --user daemon-reload
# start with SteamVR from now on (like the perf overlay), and now if SteamVR is running
systemctl --user enable "$unit" 2>/dev/null
if $was_running || systemctl --user is-active --quiet steamvr.service; then
    systemctl --user start "$unit"
fi

cat <<EOF

Frame Display is installed.
  * It starts by itself whenever SteamVR starts: your screens appear once the Mac is found.
  * On the Mac: run Frame Display (menu bar) and tick "Open at Login" so it's always there.
  * To close the screens: SteamVR dashboard, press +, pick "Frame Display" (pick it again to
    bring them back). They come back by themselves next time SteamVR starts.
  * Move a screen: drag the lavender grip under it, or the aqua button to turn it in place (twist your wrist to turn or tilt it; it snaps edge to edge, level and at the same depth as its neighbours). − and + resize, hold the blue button to move all screens together (double-tap it to line them up), the eye keeps control bars showing or lets them fade until you point at a screen, the lavender tray tucks every screen away behind a small icon (click it to bring them back, around wherever you are now), the orchid one curves a screen (flat → slight → medium → strong), the peach one turns a display to portrait or back, the green one adds a display, × (tap twice) removes one.
  * Logs: journalctl --user -u frame-display
  * Remove: $repo/packaging/frame/install.sh --uninstall
EOF
