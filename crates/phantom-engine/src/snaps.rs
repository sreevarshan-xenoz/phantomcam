use crate::gate::Gate;
use crate::{Status, lock, record};
use phantom_audio::{AudioError, AudioTransient};
use phantom_core::{Frame, Mailbox};
use phantom_gestures::{Pose, Settings, Snap, SnapCalibration, SnapDetector, TooNoisy};
use phantom_vision::{HandObservation, VisionError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub type Track = dyn FnMut(&Frame) -> Result<Option<HandObservation>, VisionError> + Send;
/// Returns the sharp sounds since the last call.
pub type Listen = dyn FnMut() -> Result<Vec<AudioTransient>, AudioError>;
pub type OpenListen = dyn Fn() -> Result<Box<Listen>, AudioError> + Send;

/// What snap detection needs. The microphone is open only while snaps are in use.
pub struct SnapInput {
    pub track: Box<Track>,
    pub listen: Box<OpenListen>,
}

pub(crate) struct SnapWorker {
    pub input: SnapInput,
    pub frames: Arc<Mailbox<Frame>>,
    pub gate: Arc<Gate>,
    pub status: Arc<Mutex<Status>>,
}

enum Mode {
    Using(SnapDetector),
    Learning(SnapCalibration),
}

const IDLE_WAIT: Duration = Duration::from_millis(20);
/// Short, so a sound is not left waiting for the next frame.
const FRAME_WAIT: Duration = Duration::from_millis(10);

impl SnapWorker {
    pub fn run(mut self, stop: &AtomicBool) {
        let mut settings = Settings::default();
        let mut mode = None;
        // `None`: not tried yet. `Some(None)`: no microphone, so movement alone has to do.
        let mut microphone: Option<Option<Box<Listen>>> = None;
        while !stop.load(Ordering::Relaxed) {
            let (view, _) = self.gate.current();
            if !view.uses_snaps() {
                (mode, microphone) = (None, None);
                self.frames.take(Duration::ZERO);
                std::thread::sleep(IDLE_WAIT);
                continue;
            }
            let listen = microphone.get_or_insert_with(|| {
                let opened = (self.input.listen)();
                lock(&self.status).microphone_error = opened.as_ref().err().map(ToString::to_string);
                opened.ok()
            });
            let sounds = match listen.as_mut().map(|listen| listen()) {
                Some(Err(e)) => {
                    lock(&self.status).microphone_error = Some(e.to_string());
                    (mode, microphone) = (None, Some(None));
                    continue;
                }
                sounds => sounds.and_then(Result::ok).unwrap_or_default(),
            };
            let has_sound = listen.is_some();
            if view.learning_snaps != matches!(mode, Some(Mode::Learning(_))) {
                mode = None;
            }
            let mode = mode.get_or_insert_with(|| {
                if view.learning_snaps {
                    return Mode::Learning(SnapCalibration::new(Instant::now(), has_sound));
                }
                let mut detector = SnapDetector::new(settings);
                detector.has_sound = has_sound;
                Mode::Using(detector)
            });
            let hand = self
                .frames
                .take(FRAME_WAIT)
                .map(|frame| (frame.captured_at, self.pose(&frame)));

            match mode {
                Mode::Using(detector) => {
                    let mut snaps: Vec<Snap> = Vec::new();
                    snaps.extend(sounds.iter().filter_map(|s| detector.sound(s.onset, s.peak)));
                    snaps.extend(hand.and_then(|(at, pose)| detector.hand(pose, at)));
                    lock(&self.status).snap_phase = detector.phase();
                    snaps.into_iter().for_each(|snap| self.snapped(snap));
                }
                Mode::Learning(learning) => {
                    let mut result = None;
                    for s in &sounds {
                        result = result.or(learning.sound(s.onset, s.peak));
                    }
                    if let Some((at, pose)) = hand {
                        result = result.or(learning.hand(pose, at));
                    }
                    {
                        let mut status = lock(&self.status);
                        status.snap_phase = learning.phase();
                        status.snaps_learned = learning.progress(Instant::now());
                    }
                    if let Some(result) = result {
                        settings = self.learned(result, settings);
                    }
                }
            }
        }
    }

    fn pose(&mut self, frame: &Frame) -> Option<Pose> {
        let start = Instant::now();
        let found = (self.input.track)(frame);
        let mut status = lock(&self.status);
        record(&mut status.timings.hand, start);
        let hand = found.unwrap_or_else(|e| {
            status.message = Some(format!("Hand tracking failed: {e}"));
            None
        });
        status.hand_seen = hand.is_some();
        hand.map(|h| Pose::new(&h.landmarks, h.captured_at))
    }

    fn snapped(&self, snap: Snap) {
        let applied = self.gate.snap(snap.at);
        let mut status = lock(&self.status);
        if applied {
            status.snaps += 1;
            status.message = None;
            record(&mut status.timings.snap, snap.at);
        } else if !self.gate.current().0.has_room {
            status.message = Some("Snap seen. Calibrate the empty room before hiding.".into());
        }
    }

    fn learned(&self, result: Result<Settings, TooNoisy>, old: Settings) -> Settings {
        self.gate.change(|v| v.learning_snaps = false);
        let mut status = lock(&self.status);
        status.snaps_learned = None;
        let (message, settings) = match result {
            Ok(new) => ("Your snap is learned.", new),
            Err(TooNoisy) => (
                "The room is as loud as your snaps. Try somewhere quieter or closer to the microphone.",
                old,
            ),
        };
        status.message = Some(message.into());
        settings
    }
}
