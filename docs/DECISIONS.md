# Decisions

| Topic | Decision | Why |
|---|---|---|
| wgpu 30.0.2, not 31 | Follow eframe/egui-wgpu 0.38.1 | It depends on wgpu 30, and the preview must share one device with the renderer |
| Rust 1.100.0 | Pinned in `rust-toolchain.toml` | Current stable; eframe needs at least 1.95 |
| nokhwa 0.10.11 | Kept, native input only | Works on the test camera. JPEG decoding is `zune-jpeg`, which avoids nokhwa's C decoder |
| ort 2.0.0-rc.15 | Exact pin, CPU provider | No stable 2.x exists and the API changes between candidates |
| ONNX Runtime telemetry | Turned off explicitly | `ort` leaves it on by default |
| Inference threads | One shared pool of 4, no spinning | Leaves CPU for calls and games |
| Virtual camera format | YUYV, one `write` per frame | The simplest path v4l2loopback supports. Not yet tested with a real consumer |
| Output safety | Refuse any device whose driver is not `v4l2 loopback` | A wrong path can never write to a physical camera |
| Frame type | Always tight RGBA8 | One format between stages; others are converted at the edges |
| Microphone on Arch | cpal's default ALSA route | It already lands in PipeWire and shares the mic: a second recorder ran alongside with 0 dropped samples. The native PipeWire backend would add a dependency for no gain |
| Clock | Video uses the driver's timestamp, audio the stream's capture time, both as `Instant` | Snap fusion needs one clock. On the test camera the video stamp is the start of exposure |
| Virtual inputs | Refused by driver (`v4l2 loopback`) on Linux, by name elsewhere | A name can be changed; the driver cannot |
| Stalled camera | Stop waits 1 s, then abandons the thread | nokhwa has no read timeout, so a dead driver would hang shutdown |
| Dependency policy | `cargo deny` in CI | Licenses must be AGPL-3.0 compatible; `self_cell` is used under Apache-2.0, not GPL-2.0 |
| Crates | `phantom-gestures` and `phantom-effects` not created | They get created when there is code for them |
| Fixture photos | Downloaded, never committed | They show real people. Hashes and reference numbers are committed |

## Findings

- **Upstream palm letterbox bug.** OpenCV Zoo computes `376 * (192 / 376)` as
  191.99 and truncates it to 191 rows, moving boxes by up to 4 px on the test
  image. `tools/reference.py` corrects that step; the port then agrees to 0.23 px.
- **Microphone DC offset.** The test laptop's input starts at -1.0 and settles
  over about 1.3 s, which hid clicks. The detector now filters DC.
