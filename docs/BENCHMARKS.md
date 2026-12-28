# Benchmarks

## 2026-12-28, development laptop (not the target machine)

Intel i5-1035G1 (4 cores), Intel UHD Graphics (Ice Lake GT1, Mesa 26.3.1, Vulkan), 15 GB RAM,
Arch Linux 6.18.65-lts, Hyprland. The laptop's NVIDIA MX250 had no working driver
and was not used. Release build, built-in 720p camera, MJPEG at 30 fps.

`phantomcam benchmark --source camera --seconds 10`, two runs, exit code 0:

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
