use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand, ValueEnum};
use phantom_audio::{Microphone, TransientDetector};
use phantom_capture::{CameraSource, CaptureThread, SyntheticSource};
use phantom_output::VirtualCameraSink;
use phantom_render::{Mode, Renderer, headless_device};
use phantom_vision::{HandDetector, HandLandmarker, Manifest, PersonSegmenter};
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(
    name = "phantomcam",
    version,
    about = "Local gesture-controlled virtual webcam (Phase 0 diagnostics)"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check GPU, camera, microphone, virtual camera and models.
    Doctor(ModelArgs),
    /// List cameras with their formats, microphones and virtual cameras.
    Devices,
    /// Verify model hashes and tensor metadata.
    Models(ModelArgs),
    /// Time capture, GPU, readback and inference. Sends nothing to a virtual camera.
    Benchmark {
        #[command(flatten)]
        input: InputArgs,
        #[command(flatten)]
        models: ModelArgs,
        #[arg(long, default_value_t = 10)]
        seconds: u64,
    },
    /// Show the input in a local window. Sends nothing to a virtual camera.
    Preview {
        #[command(flatten)]
        input: InputArgs,
    },
    /// Report snap-like sounds from the default microphone. Nothing is recorded.
    Mic {
        #[arg(long, default_value_t = 10)]
        seconds: u64,
    },
    /// Send a generated moving test pattern to a virtual camera.
    OutputTest {
        #[command(flatten)]
        input: InputArgs,
        #[arg(long)]
        device: String,
        #[arg(long)]
        seconds: Option<u64>,
    },
    /// Send the live camera, unmodified, to a virtual camera.
    Passthrough {
        #[command(flatten)]
        input: InputArgs,
        #[arg(long)]
        device: String,
        #[arg(long)]
        seconds: Option<u64>,
    },
}

#[derive(clap::Args)]
struct ModelArgs {
    #[arg(long, default_value = "models")]
    models: PathBuf,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Source {
    Camera,
    Synthetic,
}

#[derive(clap::Args)]
struct InputArgs {
    #[arg(long, value_enum, default_value = "camera")]
    source: Source,
    #[arg(long, default_value_t = 0)]
    camera: u32,
    #[arg(long, default_value_t = 1280)]
    width: u32,
    #[arg(long, default_value_t = 720)]
    height: u32,
    #[arg(long, default_value_t = 30)]
    fps: u32,
}

impl InputArgs {
    fn start(&self) -> Result<CaptureThread> {
        let &InputArgs {
            camera,
            width,
            height,
            fps,
            ..
        } = self;
        let capture = match self.source {
            Source::Camera => CaptureThread::start(move || CameraSource::open(camera, width, height, fps)),
            Source::Synthetic => {
                ensure!(width > 0 && height > 0, "width and height must be positive");
                CaptureThread::start(move || Ok(SyntheticSource::new(width, height, fps)))
            }
        }?;
        println!("input: {}", capture.description);
        Ok(capture)
    }
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    match Cli::parse().command {
        Command::Doctor(args) => doctor(args),
        Command::Devices => devices(),
        Command::Models(args) => models(args),
        Command::Benchmark { input, models, seconds } => benchmark(input, models, seconds),
        Command::Preview { input } => {
            let capture = input.start()?;
            phantom_ui::run_preview(capture).map_err(|e| anyhow::anyhow!("preview window: {e}"))
        }
        Command::Mic { seconds } => mic(seconds),
        Command::OutputTest { input, device, seconds } => {
            let capture = InputArgs {
                source: Source::Synthetic,
                ..input
            }
            .start()?;
            broadcast(capture, Mode::TestPattern, &device, input.fps, seconds)
        }
        Command::Passthrough { input, device, seconds } => {
            ensure!(input.source == Source::Camera, "use output-test for generated video");
            broadcast(input.start()?, Mode::Passthrough, &device, input.fps, seconds)
        }
    }
}

fn doctor(args: ModelArgs) -> Result<()> {
    println!(
        "phantomcam {} on {} {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let mut problems = 0;
    let mut check = |name: &str, result: Result<String>| match result {
        Ok(detail) => println!("  ok    {name}: {detail}"),
        Err(e) => {
            problems += 1;
            println!("  FAIL  {name}: {e:#}");
        }
    };
    check(
        "gpu",
        headless_device()
            .map(|(i, ..)| format!("{} ({}, {:?})", i.name, i.backend, i.device_type))
            .map_err(Into::into),
    );
    check(
        "camera",
        CameraSource::open(0, 1280, 720, 30)
            .map(|s| phantom_capture::CaptureSource::describe(&s))
            .map_err(Into::into),
    );
    check(
        "microphone",
        Microphone::open_default()
            .map(|m| format!("{} at {} Hz", m.name, m.sample_rate))
            .map_err(Into::into),
    );
    let sinks = phantom_output::devices();
    check(
        "virtual camera",
        match sinks.first() {
            Some((path, name)) => Ok(format!("{name} at {path}")),
            None => Err(anyhow::anyhow!("none found; see docs/SETUP-ARCH.md")),
        },
    );
    for model in Manifest::load(&args.models)?.models {
        let result = phantom_vision::verify(&args.models, &model.id);
        check(
            &format!("model {}", model.id),
            result.map(|()| model.file).map_err(Into::into),
        );
    }
    if problems > 0 {
        bail!("{problems} check(s) failed");
    }
    Ok(())
}

fn devices() -> Result<()> {
    println!("GPUs:");
    for a in phantom_render::adapters() {
        println!(
            "  {} ({}, {:?}, driver {} {})",
            a.name, a.backend, a.device_type, a.driver, a.driver_info
        );
    }
    println!("Cameras:");
    for camera in phantom_capture::devices()? {
        println!("  [{}] {}", camera.index(), camera.human_name());
        match camera
            .index()
            .as_index()
            .map_err(Into::into)
            .and_then(phantom_capture::formats)
        {
            Ok(formats) if formats.is_empty() => {
                println!("      no capture formats (metadata node)")
            }
            Ok(formats) => formats.iter().for_each(|f| println!("      {f}")),
            Err(e) => println!("      unavailable: {e}"),
        }
    }
    println!("Microphones:");
    phantom_audio::devices()?.iter().for_each(|m| println!("  {m}"));
    println!("Virtual cameras:");
    phantom_output::devices()
        .iter()
        .for_each(|(path, name)| println!("  {name} at {path}"));
    Ok(())
}

fn models(args: ModelArgs) -> Result<()> {
    let mut failed = false;
    for model in Manifest::load(&args.models)?.models {
        let result = phantom_vision::verify(&args.models, &model.id);
        match result {
            Ok(()) => println!("ok    {} {} ({})", model.id, model.file, model.license),
            Err(e) => {
                failed = true;
                println!("FAIL  {}: {e}", model.id);
            }
        }
    }
    ensure!(!failed, "model verification failed");
    Ok(())
}

/// Milliseconds, summarised as percentiles.
#[derive(Default)]
struct Timings(Vec<f32>);

impl Timings {
    fn add(&mut self, since: Instant) {
        self.0.push(since.elapsed().as_secs_f32() * 1000.0);
    }

    fn print(&mut self, name: &str) {
        self.0.sort_by(f32::total_cmp);
        let Some(last) = self.0.len().checked_sub(1) else {
            return println!("  {name:<26} no samples");
        };
        let at = |q: f32| self.0[(last as f32 * q).round() as usize];
        println!(
            "  {name:<26} p50 {:>6.2} ms   p95 {:>6.2} ms   max {:>6.2} ms   n={}",
            at(0.5),
            at(0.95),
            at(1.0),
            last + 1
        );
    }
}

const STALLED: Duration = Duration::from_secs(5);

fn benchmark(input: InputArgs, models: ModelArgs, seconds: u64) -> Result<()> {
    let mut person = PersonSegmenter::open(&models.models)?;
    let mut palms = HandDetector::open(&models.models)?;
    let mut hands = HandLandmarker::open(&models.models)?;
    let (info, device, queue) = headless_device()?;
    println!("gpu: {} ({})", info.name, info.backend);
    let capture = input.start()?;
    let renderer = Renderer::new(device, queue, capture.size.0, capture.size.1);

    let mut out = Vec::new();
    // Warm up, so first-use allocation is not counted.
    if let Some(frame) = capture.frames.take(STALLED) {
        renderer.render_to(&frame, Mode::Passthrough, 0.0, &mut out)?;
        person.run(&frame)?;
        palms.run(&frame)?;
    }

    println!("video path only, {seconds} s:");
    let (mut gpu, mut age) = (Timings::default(), Timings::default());
    let start = Instant::now();
    let skipped = capture.frames.overwritten();
    while start.elapsed() < Duration::from_secs(seconds) {
        let Some(frame) = capture.frames.take(STALLED) else {
            break;
        };
        let t = Instant::now();
        renderer.render_to(&frame, Mode::Passthrough, 0.0, &mut out)?;
        gpu.add(t);
        age.add(frame.captured_at);
    }
    println!(
        "  {:.1} fps, {} frames skipped",
        age.0.len() as f32 / start.elapsed().as_secs_f32(),
        capture.frames.overwritten() - skipped
    );
    gpu.print("upload+compute+readback");
    age.print("frame age after readback");

    println!("inference on the same input, one model at a time, {seconds} s:");
    let (mut seg, mut palm, mut hand) = (Timings::default(), Timings::default(), Timings::default());
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(seconds) {
        let Some(frame) = capture.frames.take(STALLED) else {
            break;
        };
        let t = Instant::now();
        person.run(&frame)?;
        seg.add(t);
        let t = Instant::now();
        let found = palms.run(&frame)?;
        palm.add(t);
        if let Some(p) = found.first() {
            let t = Instant::now();
            hands.run(&frame, p)?;
            hand.add(t);
        }
    }
    seg.print("person mask");
    palm.print("palm detection");
    hand.print("hand landmarks (if seen)");
    capture.stop().context("capture failed")
}

fn mic(seconds: u64) -> Result<()> {
    let mut mic = Microphone::open_default()?;
    println!(
        "listening on {} at {} Hz for {seconds} s; nothing is recorded",
        mic.name, mic.sample_rate
    );
    let mut detector = TransientDetector::new(mic.sample_rate);
    let (mut buffer, mut total, mut peak, mut count) = (Vec::new(), 0, 0.0f32, 0);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(seconds) {
        std::thread::sleep(Duration::from_millis(10));
        while let Some(captured_at) = mic.read(&mut buffer) {
            total += buffer.len();
            peak = buffer.iter().fold(peak, |m, s| m.max(s.abs()));
            for t in detector.push(&buffer, captured_at) {
                count += 1;
                println!(
                    "  transient at {:.2} s: peak {:.2}, {:.0} ms, high band {:.0}%{}",
                    t.onset.saturating_duration_since(start).as_secs_f32(),
                    t.peak,
                    t.duration_ms,
                    t.high_ratio * 100.0,
                    if t.clipped { ", clipped" } else { "" }
                );
            }
        }
    }
    println!(
        "{total} samples ({:.0}/s), peak {peak:.3}, {count} transients, {} dropped, {} stream errors",
        total as f32 / start.elapsed().as_secs_f32(),
        mic.dropped_samples(),
        mic.stream_errors()
    );
    ensure!(total > 0, "the microphone delivered no audio");
    Ok(())
}

fn broadcast(capture: CaptureThread, mode: Mode, path: &str, fps: u32, seconds: Option<u64>) -> Result<()> {
    let (width, height) = capture.size;
    let (_, device, queue) = headless_device()?;
    let renderer = Renderer::new(device, queue, width, height);
    let mut sink: Box<dyn VirtualCameraSink> = phantom_output::open(path, width, height, fps)?;
    println!("broadcasting {mode:?} to {path} at {width}x{height}; Ctrl-C stops");
    let mut age = Timings::default();
    let start = Instant::now();
    while seconds.is_none_or(|s| start.elapsed() < Duration::from_secs(s)) {
        let Some(mut frame) = capture.frames.take(STALLED) else {
            break;
        };
        let mut out = Vec::new();
        renderer.render_to(&frame, mode, start.elapsed().as_secs_f32(), &mut out)?;
        frame.rgba = out;
        sink.send(&frame)?;
        // Bounded, so an open-ended broadcast does not grow.
        if age.0.len() < 100_000 {
            age.add(frame.captured_at);
        }
    }
    println!("{:.1} fps", age.0.len() as f32 / start.elapsed().as_secs_f32());
    age.print("capture to virtual camera");
    capture.stop().context("capture failed")
}
