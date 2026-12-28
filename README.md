# PhantomCam

A local, native Rust virtual webcam. The goal: snap your fingers on a call and
dissolve into ash, then snap again to reappear.

**Status: early development. A manual "disappear" works in the app window, but it has
not been judged with a real person yet. There is no snap detection or effects yet, and
no platform is supported yet.** See [docs/STATUS.md](docs/STATUS.md).

Everything runs on your machine: no cloud, no account, no telemetry.

## Build

Needs Rust (the version is pinned in `rust-toolchain.toml`), a C compiler and,
on Linux, the ALSA headers. The first build downloads crates and ONNX Runtime.

```sh
tools/fetch-assets.sh        # pinned models and test images, SHA-256 checked
cargo build --release
target/release/phantomcam doctor
target/release/phantomcam app
```

In the window: calibrate the empty room (step out of the picture when asked), then
Space hides or shows you, B blanks the picture, R returns to live video.

`phantomcam --help` lists the diagnostics. Only `app --device`, `output-test` and
`passthrough` send video to a virtual camera. Linux setup for that is in
[docs/SETUP-ARCH.md](docs/SETUP-ARCH.md).

## Test

```sh
cargo test --workspace                        # no hardware or downloads needed
cargo test --workspace -- --include-ignored   # also needs a GPU and the fetched assets
```

## License

AGPL-3.0-only; see [LICENSE](LICENSE). The models are downloaded separately and are Apache-2.0.
