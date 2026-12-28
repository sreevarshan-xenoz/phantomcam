# Decisions

| Topic | Decision | Why |
|---|---|---|
| wgpu 30.0.2, not 31 | Follow eframe/egui-wgpu 0.38.1 | It depends on wgpu 30; one version keeps the build smaller |
| Separate GPU device for the engine | Changed from the plan's shared device | wgpu cannot configure a window while another thread submits to the same device, so the app crashed on start and could on any resize. The preview uploads the frame already read back for the output |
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
| Hidden video, default | Exactly the stored room picture; nothing from the camera is used | The only version that can be called private |
| Hidden video, live background | Optional. A live pixel is shown only where it already nearly matches the room | Livelier, but **not private**: someone dressed like the wall could be faintly visible. Labelled that way in the app |
| Switching to hidden or blank | Pictures carry the generation of the view they were made for, checked just before writing. The switch also waits up to 50 ms for a write in progress | Once the switch returns, no older picture starts to go out. A picture already handed over can still be on screen in the call until the next one |
| What counts as a snap | Thumb and middle finger together, a release within 120 ms without the middle finger stretching, and a sharp sound within 100 ms of it | Sound alone never counts, nor does movement alone while there is a microphone. All thresholds are starting points, not yet measured on real snaps |
| Snaps without a microphone | Movement alone, with stricter rules, and a warning in the window | Less reliable, but the buttons always work |
| When snaps are ignored | Off by default. Also ignored when blanked, while learning, for 500 ms after any other change, and 800 ms after a snap | While hidden, a false snap would reveal someone |
| Snap calibration | 3 s of room sound, then 6 snaps. Sets the contact distance and the quietest sound. Forgotten on exit | The two things that vary most. Saving settings comes later |
| Microphone and hand tracking | On their own thread, running only while snaps are in use | Slow tracking cannot hold up video, and the microphone is closed otherwise |
| GPU instance | One for the whole process, never dropped | Creating several at once crashed inside the Vulkan loader (seen in tests running in parallel) |
| Unread GPU pictures | Always waited for before their buffer is released | Unmapping while another thread completes the mapping is a fatal error in wgpu 30; it crashed about 1 test run in 5 |
| Stuck camera threads | At most 3, shown in the window, then new opens are refused | A thread stuck in a driver cannot be killed and may keep the camera busy |
| Lost audio | A gap over 20 ms restarts detection | Joining the pieces would invent a click and shift timestamps |
| Mask timing | Segment, then composite the same frame, on one thread | A late mask leaks a moving person. Only the live background needs a mask; it costs about 23 ms on the test laptop |
| Readback | Three buffers, waited for on the output thread | The render thread no longer waits for the GPU. When all are busy that frame is skipped |
| Lost camera | While hidden or blanked the output stays safe; live video becomes a slate after 1 s | Never falls back to raw video |
| Crates | `phantom-effects` not created | It gets created when there is code for it |
| Fixture photos | Downloaded, never committed | They show real people. Hashes and reference numbers are committed |

## Findings

- **Upstream palm letterbox bug.** OpenCV Zoo computes `376 * (192 / 376)` as
  191.99 and truncates it to 191 rows, moving boxes by up to 4 px on the test
  image. `tools/reference.py` corrects that step; the port then agrees to 0.23 px.
- **Microphone DC offset.** The test laptop's input starts at -1.0 and settles
  over about 1.3 s, which hid clicks. The detector now filters DC.
