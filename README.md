# Frame Mac Display

Your Mac's screens in the **Steam Frame**, like Vision Pro's Mac Virtual Display: mirror the Mac's
main display and add extra *virtual* monitors that macOS treats as real displays. Place each screen
anywhere in the room and it stays there.

Written in Rust: a menu bar app on the Mac (`mac/`) and a SteamVR overlay client on the Frame
(`frame/`), sharing a wire protocol (`crates/proto`).

> **Status: early development.** The Frame-side video pipeline works (milestone 2); the Mac app
> is next. Nothing to install yet.

## How it works

```
Mac (frame-display-mac)                          Steam Frame (frame-display)
 CGVirtualDisplay ×N + main display              SteamVR overlays (OpenVR), one per display
 ScreenCaptureKit → VideoToolbox HEVC/AV1  ─QUIC─►  iris hardware decoder (V4L2) → DMABUF
 input injection (CGEvent)               ◄───────   → Vulkan → SetOverlayTexture
                                                    laser / pinch / gaze → mouse events
```

- **Video:** low-latency HEVC (AV1 on M3+ Macs) in unreliable QUIC datagrams. A lost frame is
  dropped and the client asks for a keyframe, never waits for a retransmit.
- **Eye tracking:** the Frame's gaze (OpenVR `GetEyeTrackingData*`) tells the Mac which display you
  are looking at (full quality there, less elsewhere) and where (foveated streaming: a sharp
  region around your gaze over a lower-resolution full frame).
- **Network:** any IP link. Default: Mac on Ethernet, Frame on Wi-Fi. A direct 6 GHz link is
  planned as an experiment.

## Development

```bash
cargo test -p proto                         # protocol tests (any OS)
cargo run -p frame-display -- selftest --gpu --out clip.fmdv   # on the Frame, no VR needed
cargo run -p frame-display -- play clip.fmdv                   # shows it on a SteamVR overlay
```

Measured on the Frame (1080p HEVC): hardware decode **~1.5 ms**, zero-copy Vulkan NV12→RGBA
**~0.7 ms**, steady 90 fps on an overlay. Hardware encode (used only for tests) ~5 ms.

## Roadmap

1. Scaffold, toolchain ✔
2. Frame pipeline: V4L2 decode → Vulkan DMABUF import → SteamVR overlay ✔
3. Mac capture + encode + stream (main display)
4. Virtual displays, placement and persistence, laser input
5. Eye tracking: gaze-adaptive quality, foveated streaming, gaze-and-pinch
6. Audio, room presets, stats HUD
7. Direct-link experiments (6 GHz)
8. Release v0.1.0 (Mac `.dmg` + Frame installer)

## License

MIT. `frame/openvr/` contains Valve's OpenVR C header (BSD-3-Clause, see its LICENSE).
