Your Mac's screens in the Steam Frame: the Mac's own display plus up to six virtual monitors,
placed anywhere in your room.

**Downloads**
- `Frame-Display-…-mac.dmg`: the Mac menu bar app (macOS 14+, Apple Silicon and Intel). It isn't
  notarized: after copying it to Applications, run
  `xattr -dr com.apple.quarantine "/Applications/Frame Display.app"` once.
- `frame-display-…-steam-frame.tar.gz`: the headset app. Unpack it and run
  `./packaging/frame/install.sh`, then start it from the SteamVR dashboard's **+** menu.

Install both from the same release. See the README for setup and the controls.
