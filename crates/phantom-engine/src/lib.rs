//! Runs capture, segmentation, compositing and output. The GUI and CLI both drive this.

mod gate;
mod snaps;

pub use gate::View;
pub use phantom_gestures::{Phase, SnapCalibration};
pub use snaps::{Listen, OpenListen, SnapInput, Track};

use gate::Gate;
use phantom_capture::{CaptureError, CaptureThread};
use phantom_core::{AlphaMask, Frame, Mailbox, join_within};
use phantom_output::VirtualCameraSink;
use phantom_render::{Look, Pending, RenderError, Renderer};
use phantom_vision::{Calibration, CalibrationError, Room, VisionError, expand};
use snaps::SnapWorker;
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
    /// Allow live pixels that look like the room while hidden. See [`View::live_background`].
    SetLiveBackground(bool),
    /// Let finger snaps hide and show. Off at start. Does nothing without a [`SnapInput`].
    SetArmed(bool),
    /// Start or cancel learning the user's snap.
    LearnSnaps(bool),
    /// Learn the empty room. `ignore_person` accepts it even if someone seems to be there.
    Calibrate { ignore_person: bool },
    /// Back to plain live video, and try a lost camera again.
    Reset,
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub camera: String,
    pub view: View,
    /// Calibration progress from 0 to 1 while it runs.
    pub calibrating: Option<f32>,
    /// The last calibration was refused because someone seemed to be in view.
    pub person_seen: bool,
    pub message: Option<String>,
    /// Set once the virtual camera has failed; the preview keeps running.
    pub output_error: Option<String>,
    /// The virtual camera has not accepted a picture for over a second.
    pub output_stuck: bool,
    /// Capture threads stuck in a camera driver.
    pub stuck_cameras: usize,
    /// A hand is being followed. Only while snaps are in use, like the fields below.
    pub hand_seen: bool,
    pub snap_phase: Phase,
    /// Snaps learned so far, once it has finished listening to the room.
    pub snaps_learned: Option<usize>,
    /// Why snaps are judged by movement alone.
    pub microphone_error: Option<String>,
    /// Snaps that switched the picture.
    pub snaps: u64,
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
    pub hand: VecDeque<f32>,
    /// From the snap until the view switched.
    pub snap: VecDeque<f32>,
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
    controls: Controls,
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
        snaps: Option<SnapInput>,
    ) -> Self {
        let (commands, inbox) = mpsc::channel();
        let gate = Arc::new(Gate::default());
        let status = Arc::new(Mutex::new(Status {
            camera: capture.description.clone(),
            ..Default::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        let preview = Arc::new(Mailbox::default());
        // Unbounded, but the renderer's fixed set of readback buffers limits what is in it.
        let (output, frames) = mpsc::channel();
        let (seen, shared, open_gate) = (preview.clone(), status.clone(), gate.clone());
        threads.push(std::thread::spawn(move || {
            deliver(frames, sink, &open_gate, &seen, &shared)
        }));
        let hands = Arc::new(Mailbox::default());
        if let Some(input) = snaps {
            let (frames, status, gate, stop) = (hands.clone(), status.clone(), gate.clone(), stop.clone());
            let worker = SnapWorker {
                input,
                frames,
                gate,
                status,
            };
            threads.push(std::thread::spawn(move || worker.run(&stop)));
        }
        let worker = Worker {
            size: capture.size,
            camera: Camera::Open(capture),
            open,
            renderer,
            segment,
            output,
            hands,
            status: status.clone(),
            gate: gate.clone(),
            room: None,
            calibration: None,
            gain: [1.0; 3],
            generation: 0,
            last_frame: Instant::now(),
        };
        let stopping = stop.clone();
        threads.push(std::thread::spawn(move || worker.run(&inbox, &stopping)));
        Self {
            preview,
            controls: Controls { commands, status, gate },
            stop,
            threads,
        }
    }

    /// Applies a command. Hiding and blanking take effect before this returns:
    /// nothing older reaches the output afterwards.
    pub fn send(&self, command: Command) {
        self.controls.send(command);
    }

    pub fn status(&self) -> Status {
        let mut status = lock(&self.controls.status).clone();
        status.view = self.controls.gate.current().0;
        status.output_stuck = self.controls.gate.is_stuck();
        status.stuck_cameras = phantom_capture::stuck_threads();
        status
    }

    pub fn clear_timings(&self) {
        lock(&self.controls.status).timings = Timings::default();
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
            // A blocked output or driver must not keep the application from closing.
            let _ = join_within(thread, STOP_LIMIT);
        }
    }
}

const STOP_LIMIT: Duration = Duration::from_secs(2);

/// Everything needed to act on a command from any thread.
#[derive(Clone)]
struct Controls {
    commands: mpsc::Sender<Command>,
    status: Arc<Mutex<Status>>,
    gate: Arc<Gate>,
}

impl Controls {
    fn send(&self, command: Command) {
        {
            let mut status = lock(&self.status);
            status.message = None;
            status.person_seen = false;
        }
        match command {
            Command::ToggleHidden => {
                let mut refused = false;
                self.gate.change(|v| {
                    refused = !v.hidden && !v.has_room;
                    v.hidden = !v.hidden && v.has_room;
                });
                if refused {
                    lock(&self.status).message = Some("Calibrate the empty room before hiding.".into());
                }
            }
            Command::SetBlank(blank) => self.gate.change(|v| v.blank = blank),
            Command::SetLiveBackground(on) => self.gate.change(|v| v.live_background = on),
            Command::SetArmed(on) => self.gate.change(|v| v.armed = on),
            Command::LearnSnaps(on) => {
                self.gate.change(|v| v.learning_snaps = on);
                lock(&self.status).snaps_learned = None;
            }
            Command::Reset => {
                self.gate
                    .change(|v| (v.hidden, v.blank, v.learning_snaps) = (false, false, false));
            }
            Command::Calibrate { .. } => {}
        }
        let _ = self.commands.send(command);
    }
}

fn lock(status: &Mutex<Status>) -> MutexGuard<'_, Status> {
    status.lock().unwrap_or_else(|e| e.into_inner())
}

fn deliver(
    frames: mpsc::Receiver<(u64, Pending)>,
    mut sink: Option<Box<dyn VirtualCameraSink>>,
    gate: &Gate,
    preview: &Mailbox<Frame>,
    status: &Mutex<Status>,
) {
    while let Ok(mut next) = frames.recv() {
        // After a slow write, skip to the newest picture.
        while let Ok(newer) = frames.try_recv() {
            next = newer;
        }
        let (generation, pending) = next;
        let frame = match pending.wait() {
            Ok(frame) => frame,
            Err(e) => {
                lock(status).message = Some(e.to_string());
                continue;
            }
        };
        gate.deliver(generation, || {
            if let Some(Err(e)) = sink.as_mut().map(|s| s.send(&frame)) {
                lock(status).output_error = Some(e.to_string());
                sink = None;
            }
            record(&mut lock(status).timings.latency, frame.captured_at);
            preview.put(frame);
        });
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
    output: mpsc::Sender<(u64, Pending)>,
    /// Frames to look for a hand in.
    hands: Arc<Mailbox<Frame>>,
    status: Arc<Mutex<Status>>,
    gate: Arc<Gate>,
    room: Option<Room>,
    calibration: Option<Calibration>,
    gain: [f32; 3],
    /// Of the view the current picture is being made for.
    generation: u64,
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
            status.calibrating = self.calibration.as_ref().map(Calibration::progress);
            status.frames += frame.is_some() as u64;
        }
    }

    fn say(&self, message: impl Into<String>) {
        lock(&self.status).message = Some(message.into());
    }

    /// The parts of a command that need the camera. `Controls` has already done the rest.
    fn handle(&mut self, command: Command) {
        match command {
            Command::Calibrate { ignore_person } => self.calibration = Some(Calibration::new(ignore_person)),
            Command::Reset => {
                self.calibration = None;
                if matches!(self.camera, Camera::Lost) {
                    self.camera = reopen(None, &self.open, 1);
                }
            }
            _ => {}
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
                failed => {
                    let why = failed
                        .ok()
                        .and_then(Result::err)
                        .map_or("it came back in another mode".into(), |e| e.to_string());
                    self.say(format!("Camera lost: {why}. Check it, then press Reset to try again."));
                    self.camera = Camera::Lost;
                }
            },
            Camera::Lost => std::thread::sleep(FRAME_WAIT),
        }
        None
    }

    /// Decides what the output shows.
    fn show(&mut self, frame: Option<&Frame>) -> Result<(), RenderError> {
        // Read once: if the view changes while this picture is made, the picture is discarded.
        let (view, generation) = self.gate.current();
        self.generation = generation;
        if let Some(frame) = frame.filter(|_| view.uses_snaps()) {
            self.hands.put(frame.clone());
        }
        let blending = view.hidden && view.live_background && !view.blank;
        let mask = match frame {
            Some(frame) if blending || self.calibration.is_some() => self.mask(frame),
            _ => None,
        };
        let seen = frame.zip(mask.as_ref());
        if let Some((frame, mask)) = seen {
            self.calibrate(frame, mask)?;
        }
        let look = if view.blank {
            Look::Slate
        } else if blending {
            if let Some((frame, mask)) = seen {
                self.follow_lighting(frame, mask);
            }
            Look::Hidden {
                live: seen,
                gain: self.gain,
            }
        } else if view.hidden {
            // Nothing from the camera is involved at all.
            Look::Hidden {
                live: None,
                gain: [1.0; 3],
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
            let _ = self.output.send((self.generation, pending));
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
                self.gate.change(|v| v.has_room = true);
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
    use phantom_audio::{AudioError, AudioTransient};
    use phantom_capture::CaptureSource;
    use phantom_output::OutputError;
    use phantom_vision::HandObservation;
    use std::sync::atomic::{AtomicU8, AtomicU64};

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

    /// Records every picture when its write begins, then behaves as told.
    struct Recorder {
        sent: Arc<Mutex<Vec<Frame>>>,
        /// Milliseconds each write takes. `u64::MAX` blocks until it changes.
        delay: Arc<AtomicU64>,
    }

    impl VirtualCameraSink for Recorder {
        fn send(&mut self, frame: &Frame) -> Result<(), OutputError> {
            self.sent.lock().unwrap().push(frame.clone());
            while self.delay.load(Ordering::SeqCst) == u64::MAX {
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(self.delay.load(Ordering::SeqCst)));
            Ok(())
        }
    }

    struct Rig {
        engine: Engine,
        scene: Arc<AtomicU8>,
        /// 0: finds nobody, 1: fails, 2: answers for another frame.
        fault: Arc<AtomicU8>,
        delay: Arc<AtomicU64>,
        sent: Arc<Mutex<Vec<Frame>>>,
        fingers: Arc<Fingers>,
    }

    /// Plays a hand that slips at a chosen moment, and the sound it makes.
    #[derive(Default)]
    struct Fingers {
        slip: Mutex<Option<Instant>>,
        sounds: Mutex<Vec<AudioTransient>>,
        microphone_broken: AtomicBool,
        microphones_open: AtomicU64,
    }

    /// Counts as an open microphone until dropped.
    struct OpenMicrophone(Arc<Fingers>);

    impl Drop for OpenMicrophone {
        fn drop(&mut self) {
            self.0.microphones_open.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl Fingers {
        fn input(self: &Arc<Self>) -> SnapInput {
            let (hand, ears) = (self.clone(), self.clone());
            SnapInput {
                track: Box::new(move |frame| Ok(hand.observe(frame))),
                listen: Box::new(move || {
                    ears.microphones_open.fetch_add(1, Ordering::SeqCst);
                    let open = OpenMicrophone(ears.clone());
                    Ok(Box::new(move || {
                        if open.0.microphone_broken.load(Ordering::SeqCst) {
                            return Err(AudioError::NoDevice);
                        }
                        let now = Instant::now();
                        Ok(open
                            .0
                            .sounds
                            .lock()
                            .unwrap()
                            .extract_if(.., |s| s.onset <= now)
                            .collect())
                    }))
                }),
            }
        }

        fn observe(&self, frame: &Frame) -> Option<HandObservation> {
            let slip = (*self.slip.lock().unwrap())?;
            let ms = frame.captured_at.saturating_duration_since(slip).as_secs_f32() * 1000.0;
            let t = (ms / 30.0).min(1.0);
            let (gap, reach) = (0.12 + 0.45 * t, 1.5 - 0.6 * t);
            let mut landmarks = [[0.0; 2]; 21];
            (landmarks[9], landmarks[12]) = ([0.0, -100.0], [0.0, -100.0 * reach]);
            landmarks[4] = [100.0 * gap, -100.0 * reach];
            Some(HandObservation {
                frame_id: frame.id,
                captured_at: frame.captured_at,
                landmarks,
                confidence: 1.0,
                right: 1.0,
            })
        }
    }

    impl Rig {
        /// Holds the fingers together, then slips. Returns once it must have been noticed.
        fn snap(&self, with_sound: bool) {
            let slip = Instant::now() + Duration::from_millis(300);
            *self.fingers.slip.lock().unwrap() = Some(slip);
            if with_sound {
                let onset = slip + Duration::from_millis(7);
                let sound = AudioTransient {
                    onset,
                    peak: 0.4,
                    duration_ms: 5.0,
                    high_ratio: 0.8,
                    clipped: false,
                };
                self.fingers.sounds.lock().unwrap().push(sound);
            }
            std::thread::sleep(Duration::from_millis(600));
        }

        /// Longer than the pause needed between snaps.
        fn rest(&self) {
            *self.fingers.slip.lock().unwrap() = None;
            std::thread::sleep(Duration::from_millis(900));
        }

        fn hidden(&self) -> bool {
            self.engine.status().view.hidden
        }

        fn new() -> Self {
            let (scene, fault) = (Arc::new(AtomicU8::new(0)), Arc::new(AtomicU8::new(0)));
            let (sent, delay) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicU64::new(0)));
            let fingers = Arc::new(Fingers::default());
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
            let sink = Recorder {
                sent: sent.clone(),
                delay: delay.clone(),
            };
            let engine = Engine::start(
                open().unwrap(),
                Arc::new(open),
                Renderer::new(device, queue, SIZE.0, SIZE.1),
                Box::new(segment),
                Some(Box::new(sink)),
                Some(fingers.input()),
            );
            Self {
                fingers,
                engine,
                scene,
                fault,
                delay,
                sent,
            }
        }

        /// A calibrated room with a person now standing in it.
        fn with_person() -> Self {
            let rig = Self::new();
            rig.engine.send(Command::Calibrate { ignore_person: false });
            rig.until("calibration", |s| s.view.has_room);
            rig.scene.store(1, Ordering::SeqCst);
            rig.until_person_is_sent();
            rig
        }

        fn until(&self, what: &str, done: impl Fn(&Status) -> bool) {
            let start = Instant::now();
            while !done(&self.engine.status()) {
                assert!(
                    start.elapsed() < Duration::from_secs(20),
                    "{what}: {:?}",
                    self.engine.status().message
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        fn until_person_is_sent(&self) {
            self.sent.lock().unwrap().clear();
            self.until("person", |_| self.sent.lock().unwrap().iter().any(shows_person));
        }

        /// Every picture whose write began since the last call.
        fn take(&self) -> Vec<Frame> {
            std::mem::take(&mut self.sent.lock().unwrap())
        }

        fn wait(&self, ms: u64) -> Vec<Frame> {
            std::thread::sleep(Duration::from_millis(ms));
            self.take()
        }
    }

    fn shows_person(frame: &Frame) -> bool {
        let differs = |p: &[u8; 4]| p[..3].iter().zip(WALL).any(|(a, b)| a.abs_diff(b) > 26);
        frame.rgba.as_chunks::<4>().0.iter().any(differs)
    }

    #[test]
    #[ignore = "needs a hardware GPU"]
    fn no_visible_frame_is_sent_from_the_moment_of_hiding_or_blanking() {
        let rig = Rig::with_person();
        let mut slowest = Duration::ZERO;
        for round in 0..60 {
            // From an instant output to one slower than the camera, so pictures pile up.
            rig.delay.store([0, 3, 12, 30][round % 4], Ordering::SeqCst);
            rig.until_person_is_sent();
            // Vary where in the frame cycle the switch lands.
            std::thread::sleep(Duration::from_micros(round as u64 * 173));
            let private = if round % 2 == 0 {
                Command::ToggleHidden
            } else {
                Command::SetBlank(true)
            };
            rig.engine.send(private);
            rig.take();
            // From here on, every single picture counts.
            let start = Instant::now();
            rig.until("a private picture", |_| !rig.sent.lock().unwrap().is_empty());
            slowest = slowest.max(start.elapsed());
            let frames = rig.wait(150);
            let slate = |f: &Frame| f.rgba.as_chunks::<4>().0.iter().all(|p| p == &f.rgba[..4]);
            let safe = |f: &Frame| {
                if round % 2 == 0 {
                    !shows_person(f)
                } else {
                    slate(f) && f.rgba[0] < 60
                }
            };
            assert!(
                !frames.is_empty() && frames.iter().all(safe),
                "round {round}: {} frames",
                frames.len()
            );
            rig.engine.send(Command::Reset);
        }
        // Until then the call still shows the last visible picture. Normally under 35 ms.
        assert!(slowest < Duration::from_millis(500), "{slowest:?}");
    }

    #[test]
    #[ignore = "needs a hardware GPU"]
    fn strict_hiding_shows_exactly_the_room() {
        let rig = Rig::with_person();
        rig.engine.send(Command::ToggleHidden);
        rig.take();
        // Not even live pixels that match the wall: the picture is the stored one, byte for byte.
        for frame in rig.wait(200) {
            assert!(frame.rgba.as_chunks::<4>().0.iter().all(|p| *p == WALL));
        }
        assert!(rig.engine.status().timings.segment.len() < 200);
    }

    #[test]
    #[ignore = "needs a hardware GPU"]
    fn faults_do_not_reveal_the_person_in_either_mode() {
        for live_background in [false, true] {
            let rig = Rig::with_person();
            rig.engine.send(Command::SetLiveBackground(live_background));
            rig.engine.send(Command::ToggleHidden);
            rig.take();
            for fault in [0, 1, 2] {
                rig.fault.store(fault, Ordering::SeqCst);
                let frames = rig.wait(200);
                assert!(
                    frames.len() > 5 && !frames.iter().any(shows_person),
                    "fault {fault}, {} frames",
                    frames.len()
                );
            }
            // The camera dies and comes back with the person still there.
            rig.scene.store(2, Ordering::SeqCst);
            rig.until("camera loss", |s| {
                s.message.as_deref() == Some("Camera lost, reconnecting.")
            });
            std::thread::sleep(Duration::from_millis(300));
            rig.scene.store(1, Ordering::SeqCst);
            rig.until("reconnect", |s| s.message.as_deref() == Some("Camera reconnected."));
            let frames = rig.wait(300);
            assert!(rig.engine.status().view.hidden);
            assert!(frames.len() > 5 && !frames.iter().any(shows_person));

            rig.engine.send(Command::ToggleHidden);
            rig.until_person_is_sent();
        }
    }

    #[test]
    #[ignore = "needs a hardware GPU"]
    fn hiding_needs_a_room() {
        let rig = Rig::new();
        rig.engine.send(Command::ToggleHidden);
        let status = rig.engine.status();
        assert!(!status.view.hidden && status.message.is_some());
    }

    #[test]
    #[ignore = "needs a hardware GPU"]
    fn a_slow_output_gets_recent_frames_and_a_blocked_one_does_not_hang_anything() {
        let rig = Rig::with_person();
        rig.delay.store(100, Ordering::SeqCst);
        rig.wait(500);
        let frames = rig.wait(1000);
        let ages = frames.windows(2).map(|w| w[1].captured_at - w[0].captured_at);
        assert!((5..=11).contains(&frames.len()), "{}", frames.len());
        assert!(ages.max().unwrap() < Duration::from_millis(250));

        rig.delay.store(u64::MAX, Ordering::SeqCst);
        rig.until("stuck", |s| s.output_stuck);
        let start = Instant::now();
        rig.engine.send(Command::ToggleHidden);
        assert!(
            start.elapsed() < Duration::from_millis(200),
            "a blocked output froze the controls"
        );
        rig.take();
        rig.delay.store(0, Ordering::SeqCst);
        let frames = rig.wait(300);
        assert!(
            !frames.is_empty() && !frames.iter().any(shows_person),
            "old pictures came out after unblocking"
        );

        rig.delay.store(u64::MAX, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(100));
        let (delay, start) = (rig.delay.clone(), Instant::now());
        drop(rig);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "a blocked output froze shutdown"
        );
        delay.store(0, Ordering::SeqCst);
    }

    #[test]
    #[ignore = "needs a hardware GPU"]
    fn repeated_reconnections_leave_no_threads_behind() {
        let rig = Rig::with_person();
        rig.engine.send(Command::ToggleHidden);
        rig.take();
        for _ in 0..8 {
            rig.scene.store(2, Ordering::SeqCst);
            rig.until("camera loss", |s| {
                s.message.as_deref() == Some("Camera lost, reconnecting.")
            });
            rig.scene.store(1, Ordering::SeqCst);
            rig.until("reconnect", |s| s.message.as_deref() == Some("Camera reconnected."));
        }
        let status = rig.engine.status();
        assert_eq!(status.stuck_cameras, 0);
        assert!(status.view.hidden && !rig.take().iter().any(shows_person));
    }

    #[test]
    #[ignore = "needs a hardware GPU"]
    fn snaps_hide_and_show_only_while_armed() {
        let rig = Rig::with_person();
        rig.snap(true);
        assert!(!rig.hidden(), "not armed");
        assert_eq!(
            rig.fingers.microphones_open.load(Ordering::SeqCst),
            0,
            "the microphone is open while disarmed"
        );

        rig.engine.send(Command::SetArmed(true));
        rig.rest();
        rig.snap(true);
        assert!(rig.hidden());
        rig.take();
        rig.rest();
        let frames = rig.take();
        assert!(!frames.is_empty() && !frames.iter().any(shows_person));
        rig.snap(false);
        assert!(rig.hidden(), "a silent movement must not reveal anyone");
        rig.rest();
        rig.snap(true);
        assert!(!rig.hidden());

        // Buttons keep working, and blanking keeps snaps out.
        rig.rest();
        rig.engine.send(Command::ToggleHidden);
        rig.engine.send(Command::SetBlank(true));
        rig.rest();
        rig.snap(true);
        assert!(rig.hidden() && rig.engine.status().snaps == 2);

        rig.engine.send(Command::SetArmed(false));
        rig.engine.send(Command::Reset);
        rig.rest();
        rig.snap(true);
        assert!(!rig.hidden());
        assert_eq!(
            rig.fingers.microphones_open.load(Ordering::SeqCst),
            0,
            "the microphone was not released"
        );
    }

    #[test]
    #[ignore = "needs a hardware GPU"]
    fn losing_the_microphone_leaves_clear_movements_and_buttons() {
        let rig = Rig::with_person();
        rig.engine.send(Command::SetArmed(true));
        rig.rest();
        rig.fingers.microphone_broken.store(true, Ordering::SeqCst);
        rig.until("microphone loss", |s| s.microphone_error.is_some());
        rig.snap(false);
        assert!(rig.hidden());
        rig.engine.send(Command::ToggleHidden);
        assert!(!rig.hidden());
    }

    #[test]
    #[ignore = "needs a hardware GPU"]
    fn learning_snaps_switches_nothing() {
        let rig = Rig::with_person();
        rig.engine.send(Command::SetArmed(true));
        rig.engine.send(Command::LearnSnaps(true));
        rig.until("listening", |s| s.snaps_learned == Some(0));
        for n in 1..=SnapCalibration::SNAPS {
            rig.snap(true);
            let status = rig.engine.status();
            assert!(!status.view.hidden);
            assert_eq!(
                status.view.learning_snaps,
                n < SnapCalibration::SNAPS,
                "snap {n}: {status:?}"
            );
            rig.rest();
        }
        rig.snap(true);
        assert!(rig.hidden(), "learned settings must work");
    }
}
