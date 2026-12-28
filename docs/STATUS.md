# Status

Updated 2026-12-28. **Phase 0 (compatibility spike): in progress.** No platform
is supported yet: nothing has been seen in Discord on either OS.

## Phase 0 checklist

- [x] Workspace, pinned toolchain, diagnostics CLI
- [x] Camera enumeration, negotiation, timestamped capture (Linux)
- [x] Camera release and reopen (Linux)
- [x] wgpu compute pass and readback on a real GPU; software renderers refused
- [x] Preview window sharing one device with the renderer
- [x] Three ONNX models: pinned, hash and tensor checks, outputs compared with upstream
- [x] Microphone capture; transient detector on synthetic sounds
- [x] First timings (see BENCHMARKS.md), on the development machine only
- [x] CI builds, lints and runs the unit tests on Windows and Linux (no hardware involved)
- [ ] **BLOCKED** Virtual camera output on Linux: code written, never run against a device. Needs `v4l2loopback` installed (SETUP-ARCH.md)
- [ ] **BLOCKED** Discord round trip on Arch: needs the above and Discord
- [ ] **NOT RUN** Microphone shared with Discord
- [ ] **NOT RUN** Detection of real finger snaps
- [ ] **NOT RUN** Anything on real Windows hardware (it only builds and passes unit tests in CI)
- [ ] **NOT STARTED** Windows virtual camera backend (`open` returns an error there)
- [ ] **NOT RUN** Target laptop (Ryzen 7 5800H, RTX 3060)
- [x] Project license: AGPL-3.0-only
- [x] Dependency license and advisory audit, enforced in CI (bundled ONNX Runtime notices still to do at packaging)

## Next: Phase 1

Person mask on the GPU, empty-room calibration, compositing, the
visible/hidden/reset/privacy states, and a manual trigger. The mask, GPU and
preview parts do not depend on the blocked items.
