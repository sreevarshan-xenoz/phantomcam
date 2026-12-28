# Status

Updated 2026-12-28. **Phases 0 (compatibility spike), 1 (invisible person) and 2 (snap
detection): in progress.** No platform is supported yet: nothing has been seen in Discord on either OS.

## Phase 0 checklist

- [x] Workspace, pinned toolchain, diagnostics CLI
- [x] Camera enumeration, negotiation, timestamped capture (Linux)
- [x] Camera release and reopen (Linux)
- [x] wgpu compute pass and readback on a real GPU; software renderers refused
- [x] App window, on its own GPU device (see DECISIONS.md); survives repeated resizing
- [x] Three ONNX models: pinned, hash and tensor checks, outputs compared with upstream
- [x] Microphone capture; transient detector on synthetic sounds
- [x] Whole-pipeline timings (see BENCHMARKS.md), on the development machine only
- [x] CI builds, lints and runs the unit tests on Windows and Linux (no hardware involved)
- [ ] **BLOCKED** Virtual camera output on Linux: code written, never run against a device. Needs `v4l2loopback` installed (SETUP-ARCH.md)
- [ ] **BLOCKED** Discord round trip on Arch: needs the above and Discord
- [x] Microphone shared with another recorder through PipeWire
- [ ] **NOT RUN** Microphone shared with Discord itself
- [ ] **NOT RUN** Detection of real finger snaps
- [ ] **NOT RUN** Anything on real Windows hardware (it only builds and passes unit tests in CI)
- [ ] **NOT STARTED** Windows virtual camera backend (`open` returns an error there)
- [ ] **NOT RUN** Target laptop (Ryzen 7 5800H, RTX 3060)
- [x] Project license: AGPL-3.0-only
- [x] Dependency license and advisory audit, enforced in CI (bundled ONNX Runtime notices still to do at packaging)

## Phase 1 checklist (invisible person, manual control)

- [x] Person mask computed from the same frame it is applied to
- [x] Empty-room calibration: median of 15 frames, refuses people and motion
- [x] Visible, hidden, blank and reset, from the window or the keyboard
- [x] Strict hiding by default: the output is the stored room, byte for byte
- [x] Optional live background, not private: never more than 10% per channel away from the room, whatever the mask says
- [x] No visible picture is sent from the moment of hiding or blanking: 60 switches at varying points in the frame cycle, every picture checked, with outputs from instant to slower than the camera
- [x] Both modes tested with a model that misses the person, fails or answers for another frame, and with a camera lost and reconnected
- [x] A slow or blocked output neither builds up old pictures nor freezes the controls or shutdown
- [x] Brightness correction for exposure changes; warning when the room no longer matches
- [x] A camera stuck in its driver cannot pile up threads: at most 3, then a clear error. It may still hold the camera until it is unplugged
- [x] Lost or stalled camera is reopened in the background, up to 10 times
- [ ] **NOT RUN** A real person disappearing in a real room: edge quality, exposure shifts, reappearing elsewhere
- [ ] **BLOCKED** The same through a virtual camera and Discord
- [ ] **NOT STARTED** Refreshing the room picture over time. For now, calibrate again

## Phase 2 checklist (snap detection)

Tested with simulated hands and sounds only. **Accuracy on real snaps is unknown.**

- [x] Hand tracking on its own thread, only while snaps are in use
- [x] Movement and sound combined; lost audio does not create or misplace sounds
- [x] Simulated snaps found once at every frame offset, also with a frame lost to motion blur
- [x] Not triggered by: typing-like noise with or without a hand, silent movements, badly timed sounds, an opening hand, echoes
- [x] Off by default; ignored when blanked, while learning and right after a button; buttons always work
- [x] Losing the microphone falls back to clear movements, with a warning
- [x] Learning the user's snap (in memory only)
- [ ] **NOT RUN** Real snaps: hit rate, false triggers while talking, typing, clapping and gesturing, thresholds
- [ ] **NOT RUN** Time from a real snap to the switch
- [ ] **NOT STARTED** Saving learned settings

## Next

1. Virtual camera and Discord, once `v4l2loopback` is installed
2. A real person disappearing (Phase 1), and real snaps with `phantomcam snaps` (Phase 2)
3. Tune the thresholds from those numbers
