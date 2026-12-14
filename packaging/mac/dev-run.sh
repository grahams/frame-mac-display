#!/bin/sh
# Development loop on the Mac (works over SSH): build, sign with the dev-only identity in
# ~/Library/Keychains/frame-display-dev.keychain-db, and (re)launch the app in the GUI session
# so macOS attributes Screen Recording to the app itself. Logs: ~/Library/Logs/frame-display.log
set -eu
cd "$(dirname "$0")/../.."
KC=$HOME/Library/Keychains/frame-display-dev.keychain-db
security unlock-keychain -p fmd-dev "$KC"
export SIGN_KEYCHAIN="$KC" SIGN_IDENTITY="Frame Display Dev" PATH="$HOME/.cargo/bin:$PATH"
packaging/mac/bundle.sh
pkill -x frame-display-mac 2>/dev/null && sleep 1 || true
LOG=$HOME/Library/Logs/frame-display.log
: > "$LOG"
open -n "target/Frame Display.app" --args --log "$LOG" "$@"
sleep 3
cat "$LOG"
