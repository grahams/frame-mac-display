# Frame Display

Your Mac's screens in the **Steam Frame**, like Vision Pro's Mac Virtual Display. It mirrors the
Mac's own display and adds up to six extra *virtual* monitors that macOS treats as real displays.
You can place each screen anywhere in the room and it stays there.

There are two parts, both written in Rust: a menu bar app on the Mac (`mac/`) and a SteamVR overlay
app on the headset (`frame/`), sharing a wire protocol (`crates/proto`).

## Install

Get both downloads from the [latest release](../../releases/latest). The Mac app and the headset
app must come from the same release.

### Mac (macOS 14 or later, Apple Silicon or Intel)

1. Open `Frame-Display-…-mac.dmg` and drag **Frame Display** to Applications.
2. The app isn't notarized, so clear the download flag once:
   `xattr -dr com.apple.quarantine "/Applications/Frame Display.app"`
3. Open it. A screen icon appears in the menu bar.
4. Allow the permissions macOS asks for:
   - **Screen Recording:** to stream your screens.
   - **Local Network:** so the headset can find the Mac.
   - **Accessibility:** for clicks from the headset. Use the menu's *Allow Clicks from the
     Headset…* item.

   After updating the app, macOS may ask for these permissions again.

### Steam Frame

In Desktop Mode, open a terminal:

```bash
tar xzf frame-display-v*-steam-frame.tar.gz
cd frame-display-v*-steam-frame
./packaging/frame/install.sh
```

Everything goes into your home folder; the system isn't touched.

**There's nothing to launch:** Frame Display starts by itself whenever SteamVR starts and shows
its menu. On the Mac, tick **Open at Login** in the menu so its side is always there too. To
close Frame Display, open the SteamVR dashboard, click **+**, then **Frame Display**. Click it
again to open it. It comes back by itself the next time SteamVR starts.

- **Steam library entry (optional):** stop Steam first, then run
  `python3 ~/.local/share/frame-mac-display/steam_shortcut.py` (`--remove` takes it out again).
- **Uninstall:** `./packaging/frame/install.sh --uninstall`. Add `--purge` to forget the
  screen layout too.

Both devices need to be on the same network. For the smoothest picture, connect the Mac by
Ethernet and keep the headset on 5 or 6 GHz Wi-Fi.

## Using it

**The menu in VR** floats where you left it. Drag its header (the grip dots) to move it. It
opens while you point at it and folds down to one line when you point away. Hold the trigger
while pointing at empty space and the menu comes to where you point; press either thumbstick in
to bring the screens to you (neither while a game is running). Both are SteamVR input actions
of their own, so they can be rebound in SteamVR's controller settings.
- **Computer:** the Macs found on your network.
- **Session:** a saved setup: where every screen goes, plus how many virtual displays the Mac
  has and which are portrait. Pick one, or **New session**, then **Connect**. Tapping another
  session while connected switches to it. × deletes a session (tap twice).
- **Bring screens to me:** every screen comes back in front of you, if any got lost.
- **Presets:** Wrap around, Flat wall, Two rows, Side stacks, Overhead. Each adapts to how many
  screens you have, with the Mac's display in the middle. While a preset is on, adding or
  removing a screen re-arranges them; moving one yourself switches back to arranging by hand.
- **Settings:**
  - *Mac:* show the Mac's own display, the number of virtual displays, resolution and quality.
  - *Headset:* control bars fading or always shown, theme, holding the trigger for the menu,
    and starting with SteamVR.
- **Theme:** *Auto* follows the Mac's light or dark mode while connected, otherwise the
  headset's own preference, otherwise the time of day (dark from 7 pm to 7 am). Or pick
  *Light* or *Dark*.

**Mouse into VR** (Settings in the VR menu, or the Mac menu): push the Mac's cursor past the
outer edge of a screen (where no other display joins it) and it becomes a dot in VR, moved by
your mouse. Move the dot onto any screen and the Mac's cursor comes back right there. Clicking
with the dot works on the VR menu. Esc brings the cursor back to where it left.

**Headset only:** while **Show Mac Display in Headset** is on and the headset is connected,
the Mac's own screens go dark: external monitors and Sidecar are disconnected as if unplugged,
and the built-in screen is blacked out (it's the one you see in the headset). The menu bar shows
"Headset only". Everything comes back when the headset disconnects, the option is turned off,
or the app quits.

**Mac menu bar:**
- **Session:** switch the headset to another of its saved sessions, or start a new one (while
  connected).
- **Turn Off / Turn On:** while off, the Mac doesn't show up on the network and the headset
  can't connect (the menu bar icon is dimmed). It stays off until you turn it back on.
- **Show Mac Display in Headset:** mirrors the Mac's own screen.
- **Virtual Displays:** sets how many extra monitors there are (0–6).
- **Resolution and Quality:** set the picture size and the stream's quality.
- **Open at Login, Show Log.**

**In VR,** point the laser at a screen to use it as a mouse (trigger clicks, the thumbstick
scrolls). Under each screen is its control bar, faded almost to nothing until you point at it. Point at a button to see what it does. Its buttons, from left to right:

| Button | What it does |
| --- | --- |
| **− / +** | Standard sizes (24″, 27″, 32″, 43″, 55″…), so screens are easy to match. The thumbstick on the bar resizes one inch at a time; the size shows while you resize. |
| **Grip** (long lavender bar) | Hold and move the screen. It turns with your controller. |
| **Turn** (aqua) | Hold to turn the screen in place. |
| **Curve** (orchid) | Flat → slight → medium → strong. Thumbstick left/right on the bar fine-tunes. |
| **Move all** (sky) | Hold to move every screen together. Tap twice to lay them out in a neat row. |
| **Bars** (eye) | Control bars stay faded until you point at one (eye struck through), or always stay solid (open eye). |
| **Tuck away** (lavender) | Every screen hides behind a small icon that follows your controller; drop it anywhere. Click the icon to bring them back. If you've moved (desk → couch), they come back arranged around where you are now. |
| **Rotate** (peach) | Portrait / landscape (virtual displays). |
| **Add** (mint) | Adds a virtual display next to this one. |
| **×** (pink) | Removes this virtual display (tap twice). |

- **Snapping:** screens snap edge to edge when they touch, at the same depth, so a row of
  monitors lines up perfectly. While you move screens, each shows its number.
- **Mouse between screens:** the Mac arranges its displays the way the screens sit around you, so
  the mouse crosses from one screen to the next where they meet.
- **Saved placement:** the layout is saved per Mac. Recentering (holding the Steam button) never
  moves your screens.

## How it works

```
Mac (frame-display-mac)                          Steam Frame (frame-display)
 CGVirtualDisplay ×N + main display              SteamVR overlays (OpenVR), one per display
 ScreenCaptureKit → VideoToolbox HEVC     ─QUIC─►  iris hardware decoder (V4L2) → DMABUF
 input injection (CGEvent), arrangement  ◄───────   → Vulkan → SetOverlayTexture
 Bonjour (_framedisplay._udp)                       laser → mouse events
```

- **Video:** low-latency HEVC in unreliable QUIC datagrams. A lost frame is dropped and the
  headset asks for a keyframe; it never waits for a retransmit.
- **Measured on the Frame (1080p HEVC):** hardware decode ~1.5 ms, zero-copy Vulkan NV12→RGBA
  ~0.7 ms, a steady 90 fps per overlay.

## Development

```bash
cargo test -p proto -p frame-display                      # on the Frame (or any aarch64 Linux)
cargo test -p proto -p frame-display-mac                  # on a Mac
./packaging/frame/install.sh                              # build from source and install (Frame)
packaging/mac/bundle.sh                                   # build "target/Frame Display.app"
cargo run -p frame-display -- selftest --gpu              # Frame video pipeline, no VR needed
```

Logs:
- **Mac:** `~/Library/Logs/Frame Display.log`
- **Frame:** `journalctl --user -u frame-display`

To release, bump `version` in `Cargo.toml` and push a matching tag (`v0.1.0`). CI builds the
`.dmg` and the Frame package and publishes them.

## License

MIT. `frame/openvr/` contains Valve's OpenVR C header (BSD-3-Clause, see its LICENSE).
