#!/bin/bash
# Add Frame Display to the Steam library (a non-Steam game with artwork), for every Steam
# account on this device. Steam rewrites its shortcut list when it exits, so this stops Steam,
# writes the entry and starts Steam again. VR and the headset's view go down for about a minute.
#
# The terminal you run the installer in belongs to Steam on the Frame, so stopping Steam would
# kill it: install.sh runs this detached (systemd-run), and it logs to steam-library.log.
#   add-to-steam.sh           add (or update) the library entry
#   add-to-steam.sh --remove  take it out
set -u
data="$HOME/.local/share/frame-mac-display"
steam="$HOME/.local/share/Steam"
log="$data/steam-library.log"
mode="${1:-}"
exec >>"$log" 2>&1
echo "=== $(date '+%F %T') ${mode:-add} Steam library entry"
export XDG_RUNTIME_DIR="/run/user/$(id -u)"
export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"

backup="$HOME/Documents/steam-config-backups"
had_unit=false
systemctl --user is-active --quiet steam.service && had_unit=true
if $had_unit; then
    systemctl --user stop steam.service
elif pgrep -x steam >/dev/null; then
    steam -shutdown >/dev/null 2>&1 &
fi
for _ in $(seq 1 150); do pgrep -x steam >/dev/null || break; sleep 1; done
if pgrep -x steam >/dev/null; then
    echo "Steam didn't stop; nothing changed"
    $had_unit && systemctl --user start steam.service
    exit 1
fi
echo "Steam stopped"
for cfg in "$steam"/userdata/*/config; do
    [[ "$cfg" == */userdata/0/config ]] && continue
    mkdir -p "$backup"
    [[ -f "$cfg/shortcuts.vdf" ]] && cp "$cfg/shortcuts.vdf" "$backup/shortcuts.vdf.$(date +%Y%m%d-%H%M%S).bak"
    python3 -I "$data/steam_shortcut.py" "$cfg" "$data/bin/frame-display" "$data/steam-art" \
        "$HOME/.local/share/icons/hicolor/256x256/apps/frame-display.png" $mode
done
if $had_unit; then
    systemctl --user start steam.service
else
    setsid steam >/dev/null 2>&1 < /dev/null &
fi
echo "Steam started"
