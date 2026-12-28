# Benchmarks

## 2026-12-28, with strict hiding and snaps, development laptop (not the target machine)

Same machine and method as below. `phantomcam benchmark --seconds 8`, release build, exit code 0.

| Mode | Frame rate | Person mask p50 / p95 | Camera timestamp to output p50 / p95 |
|---|---|---|---|
| Visible | 30.0 fps | not run | 46.8 / 53.6 ms |
| Visible, snaps armed | 30.1 fps | not run | 48.4 / 56.2 ms |
| Hidden (room only) | 30.0 fps | not run | does not apply |
| Hidden, live background | 30.0 fps | 19.8 / 25.1 ms | 68.7 / 76.9 ms |
| Hidden, live background, snaps armed | 30.1 fps | 24.0 / 26.8 ms | 71.8 / 80.4 ms |

Memory: 196 MB resident with everything loaded.

**No hand was in view**, so the armed rows cover searching for a hand (every second
frame, p95 16.9 and 21.8 ms) and listening, not following a hand. Time from a real
snap to the switch has not been measured.

## 2026-12-28, whole pipeline, development laptop (not the target machine)

Same machine as below. `phantomcam benchmark --seconds 10`, release build,
built-in camera at 720p30, exit code 0. Capture, JPEG decode, segmentation when
hidden, compositing, async readback and YUYV conversion all run together. The
result is thrown away instead of going to a virtual camera.

| Measurement | Visible p50 / p95 | Hidden p50 / p95 |
|---|---|---|
| Frame rate | 30.1 fps | 30.1 fps |
| Person mask, including margin | not run | 22.7 / 25.4 ms |
| GPU submit on the render thread | 0.6 / 0.8 ms | 1.0 / 1.3 ms |
| Camera timestamp to output written | 47.8 / 53.5 ms | 71.0 / 78.8 ms |

Memory: 119 MB resident. Hand tracking, timed alone: palm 14.5 / 16.0 ms,
landmarks 9.9 / 11.3 ms (31 samples).

**What the last row covers:** this camera stamps the start of exposure, so it
includes exposure and USB transfer, about 32 ms judging by the older measurement
below. The plan's 50 ms goal excludes those. It has not been measured separately.

Not measured: a virtual camera or Discord, VRAM, sustained load, or anything under a game.

## 2026-12-28, first component timings, development laptop (not the target machine)

Intel i5-1035G1 (4 cores), Intel UHD Graphics (Ice Lake GT1, Mesa 26.3.1, Vulkan), 15 GB RAM,
Arch Linux 6.18.65-lts, Hyprland. The laptop's NVIDIA MX250 had no working driver
and was not used. Release build, built-in 720p camera, MJPEG at 30 fps.

`phantomcam benchmark` at commit 48112a3, two runs, exit code 0:

| Measurement | p50 | p95 |
|---|---|---|
| Upload, compute pass, readback | 4.5 ms | 10.4 and 11.3 ms |
| Frame age after readback | 11.5 and 12.0 ms | 17.6 and 19.6 ms |
| Person mask, per frame | 20.9 and 21.3 ms | 23.2 and 23.4 ms |
| Palm detection, per frame | 14.5 and 14.8 ms | 16.2 and 16.4 ms |

30.2 fps, no frames skipped in the video-only part. Hand landmarks: one sample
(9.4 ms), too few to report.

**What frame age covers:** from the driver handing the frame to PhantomCam, through JPEG
decode, GPU and readback. It excludes sensor exposure, USB transfer, YUYV
conversion and the virtual camera. The models ran one after another and apart
from the video timing, so these numbers do not show the full pipeline's speed.

Not measured: GPU time queries, RSS, VRAM, sustained load, anything under a call or game.
