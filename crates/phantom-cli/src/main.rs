use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand, ValueEnum};
use phantom_audio::{Ears, Microphone, TransientDetector};
use phantom_capture::{CameraSource, CaptureThread, SyntheticSource};
use phantom_engine::{Command as Action, Engine, OpenCamera, Segment, SnapInput};
use phantom_gestures::{Pose, Settings, SnapDetector};
use phantom_render::{Look, Renderer, headless_device};
use phantom_vision::{HandDetector, HandLandmarker, HandTracker, Manifest, PersonSegmenter};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Parser)]
#[command(
    name = "phantomcam",
    version,
    about = "Local gesture-controlled virtual webcam (early development)"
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
    /// Time the whole pipeline, visible and hidden, then hand tracking. Sends nothing to a virtual camera.
    Benchmark {
        #[command(flatten)]
        input: InputArgs,
        #[command(flatten)]
        models: ModelArgs,
        #[arg(long, default_value_t = 10)]
        seconds: u64,
    },
    /// Open the app window. Broadcasts only if --device is given.
    App {
        #[command(flatten)]
        input: InputArgs,
        #[command(flatten)]
        models: ModelArgs,
        /// Virtual camera to send the processed video to, such as /dev/video20.
        #[arg(long)]
        device: Option<String>,
    },
    /// Report snap-like sounds from the default microphone. Nothing is recorded.
    Mic {
        #[arg(long, default_value_t = 10)]
        seconds: u64,
    },
    /// Show what snap detection sees: hand, sounds and snaps. Nothing is recorded or sent.
    Snaps {
        #[command(flatten)]
        input: InputArgs,
        #[command(flatten)]
        models: ModelArgs,
        #[arg(long, default_value_t = 20)]
        seconds: u64,
    },
    /// Send a generated moving test pattern to a virtual camera.
    OutputTest {
        #[arg(long)]
        device: String,
        #[arg(long, default_value_t = 1280)]
        width: u32,
        #[arg(long, default_value_t = 720)]
        height: u32,
        #[arg(long, default_value_t = 30)]
        fps: u32,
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
    fn opener(&self) -> Arc<OpenCamera> {
        let &InputArgs {
            source,
            camera,
            width,
            height,
            fps,
        } = self;
        Arc::new(move || match source {
            Source::Camera => CaptureThread::start(move || CameraSource::open(camera, width, height, fps)),
            Source::Synthetic => CaptureThread::start(move || Ok(SyntheticSource::new(width, height, fps))),
        })
    }

    fn start(&self) -> Result<CaptureThread> {
        let capture = self.opener()()?;
        println!("input: {}", capture.description);
        Ok(capture)
    }
}

fn segmenter(models: &Path) -> Result<Box<Segment>> {
    let mut person = PersonSegmenter::open(models)?;
    Ok(Box::new(move |frame| person.run(frame)))
}

fn snap_input(models: &Path) -> Result<SnapInput> {
    let mut tracker = HandTracker::open(models)?;
    Ok(SnapInput {
        track: Box::new(move |frame| tracker.update(frame)),
        listen: Box::new(|| {
            let mut ears = Ears::open_default()?;
            Ok(Box::new(move || ears.listen()))
        }),
    })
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
        Command::App { input, models, device } => app(input, models, device),
        Command::Mic { seconds } => mic(seconds),
        Command::Snaps { input, models, seconds } => snaps(input, models, seconds),
        Command::OutputTest {
            device,
            width,
            height,
            fps,
            seconds,
        } => output_test(&device, (width, height), fps, seconds),
        Command::Passthrough { input, device, seconds } => {
            ensure!(input.source == Source::Camera, "use output-test for generated video");
            passthrough(input, &device, seconds)
        }
    }
}

fn app(input: InputArgs, models: ModelArgs, device: Option<String>) -> Result<()> {
    // Opened before the window, so problems are reported in the terminal.
    let capture = input.start()?;
    let segment = segmenter(&models.models)?;
    let (width, height) = capture.size;
    let sink = device
        .as_ref()
        .map(|path| phantom_output::open(path, width, height, input.fps))
        .transpose()?;
    let (_, gpu, queue) = headless_device()?;
    let renderer = Renderer::new(gpu, queue, width, height);
    let engine = Engine::start(
        capture,
        input.opener(),
        renderer,
        segment,
        sink,
        Some(snap_input(&models.models)?),
    );
    phantom_ui::run(engine, device).map_err(|e| anyhow::anyhow!("window: {e}"))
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

/// Prints percentiles of durations in milliseconds.
fn print_timings(name: &str, samples: impl IntoIterator<Item = f32>) {
    let mut sorted: Vec<f32> = samples.into_iter().collect();
    sorted.sort_by(f32::total_cmp);
    let Some(last) = sorted.len().checked_sub(1) else {
        return println!("  {name:<34} no samples");
    };
    let at = |q: f32| sorted[(last as f32 * q).round() as usize];
    println!(
        "  {name:<34} p50 {:>6.2} ms   p95 {:>6.2} ms   max {:>6.2} ms   n={}",
        at(0.5),
        at(0.95),
        at(1.0),
        last + 1
    );
}

const STALLED: Duration = Duration::from_secs(5);

/// Resident memory in MB, where the OS makes it easy to read.
fn memory() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with("VmRSS:"))?;
    Some(line.split_whitespace().nth(1)?.parse::<u64>().ok()? / 1024)
}

fn benchmark(input: InputArgs, models: ModelArgs, seconds: u64) -> Result<()> {
    let (info, device, queue) = headless_device()?;
    println!("gpu: {} ({})", info.name, info.backend);
    let capture = input.start()?;
    let (width, height) = capture.size;
    let engine = Engine::start(
        capture,
        input.opener(),
        Renderer::new(device, queue, width, height),
        segmenter(&models.models)?,
        Some(phantom_output::discard(width, height)),
        Some(snap_input(&models.models)?),
    );
    let measure = |name: &str| {
        // Let the first frames through, so start-up is not counted.
        std::thread::sleep(Duration::from_secs(1));
        engine.clear_timings();
        let (start, before) = (Instant::now(), engine.status().frames);
        std::thread::sleep(Duration::from_secs(seconds));
        let status = engine.status();
        println!(
            "{name}, {seconds} s: {:.1} fps",
            (status.frames - before) as f32 / start.elapsed().as_secs_f32()
        );
        print_timings("person mask", status.timings.segment);
        print_timings("GPU submit (does not wait)", status.timings.submit);
        print_timings("capture stamp to output written", status.timings.latency);
        print_timings("hand tracking", status.timings.hand);
    };
    measure("whole pipeline, visible");
    engine.send(Action::SetArmed(true));
    measure("whole pipeline, visible, snaps armed");
    engine.send(Action::SetArmed(false));
    // Timing needs some room picture, not a clean one, so a person in view is fine.
    engine.send(Action::Calibrate { ignore_person: true });
    let start = Instant::now();
    while !engine.status().view.has_room && start.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(50));
    }
    if engine.status().view.has_room {
        engine.send(Action::ToggleHidden);
        measure("whole pipeline, hidden, room only (latency excludes the camera)");
        engine.send(Action::SetLiveBackground(true));
        measure("whole pipeline, hidden, live background");
        engine.send(Action::SetArmed(true));
        measure("whole pipeline, hidden, live background, snaps armed");
    } else {
        println!(
            "whole pipeline, hidden: NOT RUN: {}",
            engine.status().message.unwrap_or("no room picture".into())
        );
    }
    if let Some(e) = engine.status().output_error {
        bail!("output failed: {e}");
    }
    if let Some(mb) = memory() {
        println!("memory: {mb} MB resident");
    }
    drop(engine);

    println!("hand models alone, {seconds} s:");
    let capture = input.start()?;
    let mut palms = HandDetector::open(&models.models)?;
    let mut hands = HandLandmarker::open(&models.models)?;
    let (mut palm, mut hand) = (Vec::new(), Vec::new());
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(seconds) {
        let Some(frame) = capture.frames.take(STALLED) else {
            break;
        };
        let t = Instant::now();
        let found = palms.run(&frame)?;
        palm.push(t.elapsed().as_secs_f32() * 1000.0);
        if let Some(p) = found.first() {
            let t = Instant::now();
            hands.run(&frame, p)?;
            hand.push(t.elapsed().as_secs_f32() * 1000.0);
        }
    }
    print_timings("palm detection", palm);
    print_timings("hand landmarks (if seen)", hand);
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

fn snaps(input: InputArgs, models: ModelArgs, seconds: u64) -> Result<()> {
    let capture = input.start()?;
    let mut tracker = HandTracker::open(&models.models)?;
    let mut ears = Ears::open_default()?;
    let mut detector = SnapDetector::new(Settings::default());
    println!("snap in view of the camera for {seconds} s; gap and reach are in palm lengths");
    let (start, mut frames, mut hands, mut sounds, mut found) = (Instant::now(), 0, 0, 0, 0);
    let seconds_at = |at: Instant| at.saturating_duration_since(start).as_secs_f32();
    let mut phase = detector.phase();
    while start.elapsed() < Duration::from_secs(seconds) {
        let mut snaps = Vec::new();
        for s in ears.listen()? {
            sounds += 1;
            println!("  {:6.2} s  sound, peak {:.2}", seconds_at(s.onset), s.peak);
            snaps.extend(detector.sound(s.onset, s.peak));
        }
        if let Some(frame) = capture.frames.take(Duration::from_millis(10)) {
            let hand = tracker.update(&frame)?;
            let pose = hand.map(|h| Pose::new(&h.landmarks, h.captured_at));
            frames += 1;
            hands += pose.is_some() as u32;
            snaps.extend(detector.hand(pose, frame.captured_at));
            if let Some(p) = pose.filter(|_| detector.phase() != phase || frames % 15 == 0) {
                let at = seconds_at(p.at);
                println!(
                    "  {at:6.2} s  hand {:?}, gap {:.2}, reach {:.2}",
                    detector.phase(),
                    p.gap,
                    p.reach
                );
            }
            phase = detector.phase();
        }
        for snap in snaps {
            found += 1;
            println!(
                "  {:6.2} s  SNAP, gap {:.2}, decided {:.0} ms later",
                seconds_at(snap.at),
                snap.gap,
                snap.at.elapsed().as_secs_f32() * 1000.0
            );
        }
    }
    println!("{found} snaps, {sounds} sounds, hand seen in {hands} of {frames} frames");
    Ok(())
}

fn output_test(path: &str, (width, height): (u32, u32), fps: u32, seconds: Option<u64>) -> Result<()> {
    let mut sink = phantom_output::open(path, width, height, fps)?;
    let (_, device, queue) = headless_device()?;
    let renderer = Renderer::new(device, queue, width, height);
    println!("sending a generated test pattern to {path} at {width}x{height}; Ctrl-C stops");
    let start = Instant::now();
    let mut frames = 0;
    while seconds.is_none_or(|s| start.elapsed() < Duration::from_secs(s)) {
        let look = Look::TestPattern {
            seconds: start.elapsed().as_secs_f32(),
        };
        if let Some(pending) = renderer.compose(look)? {
            sink.send(&pending.wait()?)?;
            frames += 1;
        }
        let next = start + Duration::from_secs(1) * frames / fps.max(1);
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
    }
    println!(
        "{frames} frames, {:.1} fps",
        frames as f32 / start.elapsed().as_secs_f32()
    );
    Ok(())
}

fn passthrough(input: InputArgs, path: &str, seconds: Option<u64>) -> Result<()> {
    let capture = input.start()?;
    let (width, height) = capture.size;
    let sink = phantom_output::open(path, width, height, input.fps)?;
    let (_, device, queue) = headless_device()?;
    let renderer = Renderer::new(device, queue, width, height);
    let no_mask: Box<Segment> = Box::new(|_| unreachable!("passthrough never hides"));
    let engine = Engine::start(capture, input.opener(), renderer, no_mask, Some(sink), None);
    println!("sending LIVE CAMERA to {path} at {width}x{height}; Ctrl-C stops");
    let start = Instant::now();
    while engine.is_running() && seconds.is_none_or(|s| start.elapsed() < Duration::from_secs(s)) {
        std::thread::sleep(Duration::from_millis(100));
        if let Some(e) = engine.status().output_error {
            bail!("virtual camera: {e}");
        }
    }
    let status = engine.status();
    println!("{:.1} fps", status.frames as f32 / start.elapsed().as_secs_f32());
    print_timings("capture stamp to virtual camera", status.timings.latency);
    Ok(())
}
