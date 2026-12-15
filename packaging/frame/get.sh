#!/bin/bash
# Install or update Frame Display on the Steam Frame from the latest GitHub release.
#
#   bash <(curl -fsSL https://raw.githubusercontent.com/roylet/frame-mac-display/main/packaging/frame/get.sh)
#
# It downloads the release's Steam Frame package, checks it against the SHA-256 checksum GitHub
# publishes for it, unpacks it to a temporary folder and runs its install.sh. Options go to
# install.sh: --no-steam-library, --steam-library, --uninstall [--purge].
# FRAME_DISPLAY_VERSION=v0.5.0 installs that release instead of the latest.
# The app's own "Update" button (menu > Settings) runs this same script.
set -euo pipefail
repo=roylet/frame-mac-display
say() { printf '\033[1m==> %s\033[0m\n' "$*"; }

[[ "$(uname -m)" == aarch64 ]] || { echo "This installs the Steam Frame side (aarch64 Linux)."; exit 1; }

tag="${FRAME_DISPLAY_VERSION:-latest}"
if [[ $tag == latest ]]; then
    api="https://api.github.com/repos/$repo/releases/latest"
else
    api="https://api.github.com/repos/$repo/releases/tags/$tag"
fi
say "Finding the release ($tag)"
json="$(curl -fsSL --retry 3 -H 'Accept: application/vnd.github+json' "$api")"
# tag, package URL and its checksum, one per line
mapfile -t found < <(python3 -I -c '
import json, re, sys
r = json.load(sys.stdin)
for a in r["assets"]:
    if re.fullmatch(r"frame-display-v[0-9.]+-steam-frame\.tar\.gz", a["name"]):
        print(r["tag_name"]); print(a["browser_download_url"]); print(a.get("digest") or "")
        break
' <<<"$json")
[[ ${#found[@]} == 3 ]] || { echo "No Steam Frame package in release $tag."; exit 1; }
version="${found[0]}" url="${found[1]}" digest="${found[2]}"
[[ $digest == sha256:* ]] || { echo "GitHub gave no checksum for the package; not installing it."; exit 1; }

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
say "Downloading Frame Display $version"
curl -fL --retry 3 --progress-bar -o "$tmp/package.tar.gz" "$url"
echo "${digest#sha256:}  $tmp/package.tar.gz" | sha256sum --check --quiet \
    || { echo "The download doesn't match its checksum; not installing it."; exit 1; }
tar xzf "$tmp/package.tar.gz" -C "$tmp"
top="$(find "$tmp" -mindepth 1 -maxdepth 1 -type d -name 'frame-display-v*' | head -1)"
[[ -n $top ]] || { echo "The package is missing its folder."; exit 1; }
bash "$top/packaging/frame/install.sh" "$@"
