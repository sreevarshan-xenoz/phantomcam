# Test matrix

PASS means it ran and was checked. CI covers only the automated, non-hardware rows.

## Automated

| Area | Command | Development laptop |
|---|---|---|
| Unit tests | `cargo test --workspace` | PASS |
| Compositor: exact live video, privacy limit, bounded readback | `-- --include-ignored` | PASS (Intel UHD, Vulkan) |
| Engine: no leaks from the moment of hiding, faults, slow and blocked output, 8 reconnections, snaps | `-- --include-ignored` | PASS |
| Licenses and advisories | `cargo deny check` | PASS |
| Models against upstream reference | `-- --include-ignored` | PASS |
| Lint | `cargo clippy --workspace --all-targets -- -D warnings` | PASS |

## Real hardware

| Check | Arch, development laptop | Arch, target laptop | Windows 11 |
|---|---|---|---|
| Camera 720p30 capture | PASS | NOT RUN | NOT RUN |
| Camera released and reopened | PASS | NOT RUN | NOT RUN |
| App window, 11 resizes | PASS, synthetic input | NOT RUN | NOT RUN |
| Microphone capture | PASS | NOT RUN | NOT RUN |
| Microphone shared with another app | PASS, `parec` | NOT RUN | NOT RUN |
| Real person hidden in a real room | NOT RUN | NOT RUN | NOT RUN |
| Real finger snaps detected | NOT RUN | NOT RUN | NOT RUN |
| Physical camera refused as output | PASS | NOT RUN | n/a |
| Virtual camera test pattern | BLOCKED, no v4l2loopback | NOT RUN | NOT IMPLEMENTED |
| Virtual camera live passthrough | BLOCKED, no v4l2loopback | NOT RUN | NOT IMPLEMENTED |
| Discord | BLOCKED | NOT RUN | NOT IMPLEMENTED |
| Camera unplugged while running | NOT RUN | NOT RUN | NOT RUN |
