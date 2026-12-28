//! Runs capture, segmentation, compositing and output. The GUI and CLI both drive this.

use phantom_capture::{CaptureError, CaptureThread};
use phantom_core::{AlphaMask, Frame, Mailbox};
use phantom_output::VirtualCameraSink;
use phantom_render::{Look, Pending, RenderError, Renderer};
use phantom_vision::{Calibration, CalibrationError, Room, VisionError, expand};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Hide the person, or show them again. Hiding needs a calibrated room.
    ToggleHidden,
    /// Replace the picture with a plain slate. Overrides everything else.
    SetBlank(bool),
    /// Learn the empty room. `ignore_person` accepts it even if someone seems to be there.
    Calibrate { ignore_person: bool },
    /// Back to plain live video, and try a lost camera again.
    Reset,
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub camera: String,
    pub hidden: bool,
    pub blank: bool,
    pub has_room: bool,
    /// Calibration progress from 0 to 1 while it runs.
    pub calibrating: Option<f32>,
    /// The last calibration was refused because someone seemed to be in view.
    pub person_seen: bool,
    pub message: Option<String>,
    /// Set once the virtual camera has failed; the preview keeps running.
    pub output_error: Option<String>,
    pub frames: u64,
    pub timings: Timings,
}

/// Recent durations in milliseconds.
#[derive(Clone, Debug, Default)]
pub struct Timings {
    pub segment: VecDeque<f32>,
    /// Handing work to the GPU, without waiting for it.
    pub submit: VecDeque<f32>,
    /// From the driver's capture timestamp until the frame was written to the output, if there is one.
    pub latency: VecDeque<f32>,
}

fn record(samples: &mut VecDeque<f32>, since: Instant) {
    if samples.len() == 2000 {
        samples.pop_front();
    }
    samples.push_back(since.elapsed().as_secs_f32() * 1000.0);
}

pub type OpenCamera = dyn Fn() -> Result<CaptureThread, CaptureError> + Send + Sync;
pub type Segment = dyn FnMut(&Frame) -> Result<AlphaMask, VisionError> + Send;

pub struct Engine {
    /// Processed frames, exactly as sent to the output, for a local preview.
    pub preview: Arc<Mailbox<Frame>>,
    commands: mpsc::Sender<Command>,
    status: Arc<Mutex<Status>>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Engine {
    /// Starts showing live video. `capture` is the already open camera, `open`
    /// reopens it if it is lost, and `renderer` must have been made for its size.
    pub fn start(
        capture: CaptureThread,
        open: Arc<OpenCamera>,
        renderer: Renderer,
        segment: Box<Segment>,
        sink: Option<Box<dyn VirtualCameraSink>>,
    ) -> Self {
        let (commands, inbox) = mpsc::channel();
        let status = Arc::new(Mutex::new(Status {
            camera: capture.description.clone(),
            ..Default::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        let preview = Arc::new(Mailbox::default());
        // Unbounded, but the renderer's fixed set of readback buffers limits what is in it.
        let (output, frames) = mpsc::channel();
        let (seen, shared) = (preview.clone(), status.clone());
        threads.push(std::thread::spawn(move || deliver(frames, sink, &seen, &shared)));
        let worker = Worker {
            size: capture.size,
            camera: Camera::Open(capture),
            open,
            renderer,
            segment,
            output,
            status: status.clone(),
            room: None,
            calibration: None,
            gain: [1.0; 3],
            hidden: false,
            blank: false,
            last_frame: Instant::now(),
        };
        let stopping = stop.clone();
        threads.push(std::thread::spawn(move || worker.run(&inbox, &stopping)));
        Self {
            preview,
            commands,
            status,
            stop,
            threads,
        }
    }

    pub fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    pub fn status(&self) -> Status {
        lock(&self.status).clone()
    }

    pub fn clear_timings(&self) {
        lock(&self.status).timings = Timings::default();
    }

    /// False if the engine died, in which case nothing more is sent to the output.
    pub fn is_running(&self) -> bool {
        self.threads.last().is_some_and(|t| !t.is_finished())
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for thread in self.threads.drain(..).rev() {
            let _ = thread.join();
        }
    }
}

fn lock(status: &Mutex<Status>) -> MutexGuard<'_, Status> {
    status.lock().unwrap_or_else(|e| e.into_inner())
}

fn deliver(
    frames: mpsc::Receiver<Pending>,
    mut sink: Option<Box<dyn VirtualCameraSink>>,
    preview: &Mailbox<Frame>,
    status: &Mutex<Status>,
) {
    for pending in frames {
        let frame = match pending.wait() {
            Ok(frame) => frame,
            Err(e) => {
                let mut status = lock(status);
                status.message = Some(e.to_string());
                continue;
            }
        };
        if let Some(Err(e)) = sink.as_mut().map(|s| s.send(&frame)) {
            lock(status).output_error = Some(e.to_string());
            sink = None;
        }
        record(&mut lock(status).timings.latency, frame.captured_at);
        preview.put(frame);
    }
}

enum Camera {
    Open(CaptureThread),
    Reopening {
        attempt: u32,
        result: mpsc::Receiver<Result<CaptureThread, CaptureError>>,
    },
    Lost,
}

const FRAME_WAIT: Duration = Duration::from_millis(100);
/// How long live video may freeze before a slate replaces it.
const FREEZE_LIMIT: Duration = Duration::from_secs(1);
/// How long a camera may deliver nothing before it is reopened.
const STALL_LIMIT: Duration = Duration::from_secs(5);
const REOPEN_ATTEMPTS: u32 = 10;
/// Mask pixels added around the person.
const MASK_MARGIN: usize = 5;

struct Worker {
    size: (u32, u32),
    camera: Camera,
    open: Arc<OpenCamera>,
    renderer: Renderer,
    segment: Box<Segment>,
    output: mpsc::Sender<Pending>,
    status: Arc<Mutex<Status>>,
    room: Option<Room>,
    calibration: Option<Calibration>,
    gain: [f32; 3],
    hidden: bool,
    blank: bool,
    last_frame: Instant,
}

impl Worker {
    fn run(mut self, inbox: &mpsc::Receiver<Command>, stop: &AtomicBool) {
        while !stop.load(Ordering::Relaxed) {
            let frame = self.next_frame();
            // After waiting for the frame, so a command always applies to it.
            for command in inbox.try_iter() {
                self.handle(command);
            }
            if let Err(e) = self.show(frame.as_ref()) {
                self.say(e.to_string());
            }
            let mut status = lock(&self.status);
            status.hidden = self.hidden;
            status.blank = self.blank;
            status.has_room = self.room.is_some();
            status.calibrating = self.calibration.as_ref().map(Calibration::progress);
            status.frames += frame.is_some() as u64;
        }
    }

    fn say(&self, message: impl Into<String>) {
        lock(&self.status).message = Some(message.into());
    }

    fn handle(&mut self, command: Command) {
        let mut status = lock(&self.status);
        status.message = None;
        status.person_seen = false;
        match command {
            Command::ToggleHidden if !self.hidden && self.room.is_none() => {
                status.message = Some("Calibrate the empty room before hiding.".into());
            }
            Command::ToggleHidden => self.hidden = !self.hidden,
            Command::SetBlank(blank) => self.blank = blank,
            Command::Calibrate { ignore_person } => self.calibration = Some(Calibration::new(ignore_person)),
            Command::Reset => {
                (self.hidden, self.blank, self.calibration) = (false, false, None);
                if matches!(self.camera, Camera::Lost) {
                    self.camera = reopen(None, &self.open, 1);
                }
            }
        }
    }

    fn next_frame(&mut self) -> Option<Frame> {
        match &self.camera {
            Camera::Open(capture) => {
                if let Some(frame) = capture.frames.take(FRAME_WAIT) {
                    self.last_frame = Instant::now();
                    return Some(frame);
                }
                if capture.frames.is_closed() || self.last_frame.elapsed() > STALL_LIMIT {
                    self.say("Camera lost, reconnecting.");
                    let old = std::mem::replace(&mut self.camera, Camera::Lost);
                    self.camera = reopen(Some(old), &self.open, 1);
                }
            }
            Camera::Reopening { attempt, result } => match result.recv_timeout(FRAME_WAIT) {
                Ok(Ok(capture)) if capture.size == self.size => {
                    self.say("Camera reconnected.");
                    self.last_frame = Instant::now();
                    self.camera = Camera::Open(capture);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                failed if *attempt < REOPEN_ATTEMPTS => {
                    let next = attempt + 1;
                    // Drops a camera that came back with another size, off this thread.
                    let old = failed.ok().and_then(Result::ok).map(Camera::Open);
                    self.camera = reopen(old, &self.open, next);
                }
                _ => {
                    self.say("Camera lost. Check it, then press Reset to try again.");
                    self.camera = Camera::Lost;
                }
            },
            Camera::Lost => std::thread::sleep(FRAME_WAIT),
        }
        None
    }

    /// Decides what the output shows. Raw video appears only in the last case.
    fn show(&mut self, frame: Option<&Frame>) -> Result<(), RenderError> {
        let mask = match frame {
            Some(frame) if self.hidden || self.calibration.is_some() => self.mask(frame),
            _ => None,
        };
        let seen = frame.zip(mask.as_ref());
        if let Some((frame, mask)) = seen {
            self.calibrate(frame, mask)?;
        }
        let look = if self.blank {
            Look::Slate
        } else if self.hidden {
            if let Some((frame, mask)) = seen {
                self.follow_lighting(frame, mask);
            }
            Look::Hidden {
                live: seen,
                gain: self.gain,
            }
        } else {
            match frame {
                Some(frame) => Look::Live(frame),
                // A short gap: leave the last picture up.
                None if self.last_frame.elapsed() < FREEZE_LIMIT => return Ok(()),
                None => Look::Slate,
            }
        };
        let start = Instant::now();
        let pending = self.renderer.compose(look)?;
        record(&mut lock(&self.status).timings.submit, start);
        if let Some(pending) = pending {
            let _ = self.output.send(pending);
        }
        Ok(())
    }

    /// The person mask for this frame. `None` if that failed, which hides everything live.
    fn mask(&mut self, frame: &Frame) -> Option<AlphaMask> {
        let start = Instant::now();
        match (self.segment)(frame) {
            Ok(mut mask) => {
                expand(&mut mask, MASK_MARGIN);
                record(&mut lock(&self.status).timings.segment, start);
                Some(mask)
            }
            Err(e) => {
                self.say(format!("Person detection failed: {e}"));
                None
            }
        }
    }

    fn calibrate(&mut self, frame: &Frame, mask: &AlphaMask) -> Result<(), RenderError> {
        let Some(calibration) = &mut self.calibration else {
            return Ok(());
        };
        match calibration.add(frame, mask) {
            Ok(None) => return Ok(()),
            Ok(Some(room)) => {
                self.renderer.set_room(&room.frame)?;
                (self.room, self.gain) = (Some(room), [1.0; 3]);
                self.say("Room saved.");
            }
            Err(e) => {
                lock(&self.status).person_seen = e == CalibrationError::PersonVisible;
                self.say(format!("Calibration stopped: {e}."));
            }
        }
        self.calibration = None;
        Ok(())
    }

    fn follow_lighting(&mut self, frame: &Frame, mask: &AlphaMask) {
        let Some(found) = self.room.as_ref().and_then(|room| room.compare(frame, mask)) else {
            return;
        };
        if found.changed > 0.4 {
            // Something other than lighting changed, possibly a person the mask
            // missed, so its colours must not tint the room.
            self.say("The room looks different now. You stay hidden, but calibrate again for a better picture.");
            return;
        }
        // Eased, so the picture does not flicker with small changes.
        for (gain, new) in self.gain.iter_mut().zip(found.gain) {
            *gain += (new - *gain) * 0.2;
        }
    }
}

/// Releases `old` and opens the camera again on another thread, since drivers can block.
fn reopen(old: Option<Camera>, open: &Arc<OpenCamera>, attempt: u32) -> Camera {
    let (tx, result) = mpsc::channel();
    let open = open.clone();
    std::thread::spawn(move || {
        drop(old);
        std::thread::sleep(Duration::from_millis(500) * attempt.min(6));
        let _ = tx.send(open());
    });
    Camera::Reopening { attempt, result }
}

// These need a real GPU: `cargo test -- --ignored`.
#[cfg(test)]
mod tests {
    use super::*;
    use phantom_capture::CaptureSource;
    use phantom_output::OutputError;
    use std::sync::atomic::AtomicU8;

    const SIZE: (u32, u32) = (64, 48);
    const WALL: [u8; 4] = [120, 130, 140, 255];
    const PERSON: [u8; 4] = [255, 0, 255, 255];

    /// 0: empty room, 1: person fills half the view, 2: camera fails.
    struct FakeCamera {
        scene: Arc<AtomicU8>,
        id: u64,
    }

    impl CaptureSource for FakeCamera {
        fn describe(&self) -> String {
            "fake".into()
        }
        fn size(&self) -> (u32, u32) {
            SIZE
        }
        fn next_frame(&mut self) -> Result<Frame, CaptureError> {
            std::thread::sleep(Duration::from_millis(5));
            let scene = self.scene.load(Ordering::SeqCst);
            if scene == 2 {
                return Err(CaptureError::ThreadDied);
            }
            self.id += 1;
            let pixel = |x| if scene == 1 && x < SIZE.0 / 2 { PERSON } else { WALL };
            let rgba = (0..SIZE.0 * SIZE.1).flat_map(|i| pixel(i % SIZE.0)).collect();
            Ok(Frame::new(self.id, Instant::now(), SIZE.0, SIZE.1, rgba)?)
        }
    }

    struct Recorder(Arc<Mutex<Vec<Frame>>>);

    impl VirtualCameraSink for Recorder {
        fn send(&mut self, frame: &Frame) -> Result<(), OutputError> {
            self.0.lock().unwrap().push(frame.clone());
            Ok(())
        }
    }

    struct Rig {
        engine: Engine,
        scene: Arc<AtomicU8>,
        /// 0: finds nobody, 1: fails, 2: answers for another frame.
        fault: Arc<AtomicU8>,
        sent: Arc<Mutex<Vec<Frame>>>,
    }

    impl Rig {
        fn new() -> Self {
            let (scene, fault) = (Arc::new(AtomicU8::new(0)), Arc::new(AtomicU8::new(0)));
            let sent = Arc::new(Mutex::new(Vec::new()));
            let camera = scene.clone();
            let open = move || {
                let scene = camera.clone();
                CaptureThread::start(move || match scene.load(Ordering::SeqCst) {
                    2 => Err(CaptureError::NotFound(0)),
                    _ => Ok(FakeCamera { scene, id: 0 }),
                })
            };
            let faults = fault.clone();
            let segment = move |frame: &Frame| {
                let frame_id = match faults.load(Ordering::SeqCst) {
                    1 => return Err(VisionError::Corrupt("test".into())),
                    2 => frame.id + 1,
                    _ => frame.id,
                };
                Ok(AlphaMask {
                    frame_id,
                    width: 192,
                    height: 192,
                    values: vec![0.0; 192 * 192],
                })
            };
            let (_, device, queue) = phantom_render::headless_device().unwrap();
            let engine = Engine::start(
                open().unwrap(),
                Arc::new(open),
                Renderer::new(device, queue, SIZE.0, SIZE.1),
                Box::new(segment),
                Some(Box::new(Recorder(sent.clone()))),
            );
            Self {
                engine,
                scene,
                fault,
                sent,
            }
        }

        fn until(&self, what: &str, done: impl Fn(&Status) -> bool) {
            let start = Instant::now();
            while !done(&self.engine.status()) {
                assert!(
                    start.elapsed() < Duration::from_secs(20),
                    "{what}: {:?}",
                    self.engine.status().message
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        /// What reaches the output over the next while, ignoring frames already on their way.
        fn output(&self, during: Duration) -> Vec<Frame> {
            std::thread::sleep(Duration::from_millis(150));
            self.sent.lock().unwrap().clear();
            std::thread::sleep(during);
            std::mem::take(&mut self.sent.lock().unwrap())
        }

        fn calibrated() -> Self {
            let rig = Self::new();
            rig.engine.send(Command::Calibrate { ignore_person: false });
            rig.until("calibration", |s| s.has_room);
            rig
        }
    }

    fn shows_person(frames: &[Frame]) -> bool {
        frames
            .iter()
            .flat_map(|f| f.rgba.as_chunks::<4>().0)
            .any(|p| p[..3].iter().zip(WALL).any(|(a, b)| a.abs_diff(b) > 26))
    }

    #[test]
    #[ignore = "needs a hardware GPU"]
    fn nothing_raw_leaks_while_hidden() {
        let rig = Rig::calibrated();
        rig.scene.store(1, Ordering::SeqCst);
        assert!(shows_person(&rig.output(Duration::from_millis(200))));

        rig.engine.send(Command::ToggleHidden);
        rig.until("hide", |s| s.hidden);
        for fault in [0, 1, 2] {
            rig.fault.store(fault, Ordering::SeqCst);
            let frames = rig.output(Duration::from_millis(300));
            assert!(
                frames.len() > 5 && !shows_person(&frames),
                "fault {fault}, {} frames",
                frames.len()
            );
        }

        // The camera dies and comes back with the person still there.
        rig.scene.store(2, Ordering::SeqCst);
        rig.until("camera loss", |s| {
            s.message.as_deref() == Some("Camera lost, reconnecting.")
        });
        let frames = rig.output(Duration::from_millis(500));
        assert!(!frames.is_empty() && !shows_person(&frames));
        rig.fault.store(0, Ordering::SeqCst);
        rig.sent.lock().unwrap().clear();
        rig.scene.store(1, Ordering::SeqCst);
        rig.until("reconnect", |s| s.message.as_deref() == Some("Camera reconnected."));
        std::thread::sleep(Duration::from_millis(300));
        assert!(rig.engine.status().hidden);
        assert!(!shows_person(&rig.sent.lock().unwrap()));

        rig.engine.send(Command::ToggleHidden);
        rig.until("show", |s| !s.hidden);
        assert!(shows_person(&rig.output(Duration::from_millis(200))));
    }

    #[test]
    #[ignore = "needs a hardware GPU"]
    fn blank_wins_and_reset_restores_live_video() {
        let rig = Rig::new();
        rig.scene.store(1, Ordering::SeqCst);
        rig.engine.send(Command::ToggleHidden);
        rig.until("refusal", |s| s.message.is_some());
        assert!(!rig.engine.status().hidden, "hid without a room");

        rig.engine.send(Command::SetBlank(true));
        rig.engine.send(Command::ToggleHidden);
        rig.until("blank", |s| s.blank);
        let frames = rig.output(Duration::from_millis(200));
        let first = frames[0].rgba[..4].to_vec();
        assert!(
            frames
                .iter()
                .all(|f| f.rgba.as_chunks::<4>().0.iter().all(|p| p == &first[..]))
        );

        rig.engine.send(Command::Reset);
        rig.until("reset", |s| !s.blank);
        assert!(shows_person(&rig.output(Duration::from_millis(200))));
    }

    #[test]
    #[ignore = "needs a hardware GPU"]
    fn hundred_toggles_end_where_they_started() {
        let rig = Rig::calibrated();
        rig.scene.store(1, Ordering::SeqCst);
        for i in 0..100 {
            rig.engine.send(Command::ToggleHidden);
            rig.until("toggle", |s| s.hidden == (i % 2 == 0));
        }
        assert!(rig.engine.is_running() && rig.engine.status().output_error.is_none());
        assert!(shows_person(&rig.output(Duration::from_millis(200))));
    }
}
