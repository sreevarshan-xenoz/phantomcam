//! Recognises a finger snap from hand landmarks and sharp sounds.
//!
//! A snap is: thumb and middle finger held together, a quick release in which the
//! middle finger folds down (it does not when a hand merely opens), and a sharp
//! sound at that moment. Without a microphone the movement has to be clearer.
//! Sound alone never counts. The numbers are starting points until measured on
//! real snaps; calibration adapts the two that vary most between people.

mod calibration;

pub use calibration::{SnapCalibration, TooNoisy};

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// MediaPipe's 21 hand points, in pixels.
pub type Landmarks = [[f32; 2]; 21];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// Thumb and middle finger count as touching below this gap, in palm lengths.
    pub contact: f32,
    /// Quietest sound accepted, as a peak from 0 to 1.
    pub min_peak: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            contact: 0.3,
            min_peak: 0.05,
        }
    }
}

/// How the hand looks, in palm lengths, so distance to the camera does not matter.
#[derive(Clone, Copy, Debug)]
pub struct Pose {
    pub at: Instant,
    /// Thumb tip to middle fingertip.
    pub gap: f32,
    /// Wrist to middle fingertip: about 2 stretched, below 1 folded.
    pub reach: f32,
}

impl Pose {
    pub fn new(hand: &Landmarks, at: Instant) -> Self {
        let distance = |a: usize, b: usize| (hand[a][0] - hand[b][0]).hypot(hand[a][1] - hand[b][1]);
        // Either can look short when the hand is turned, rarely both.
        let palm = distance(0, 9).max(distance(5, 17) * 1.2).max(f32::MIN_POSITIVE);
        Self {
            at,
            gap: distance(4, 12) / palm,
            reach: distance(0, 12) / palm,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Snap {
    pub at: Instant,
    /// Smallest gap while the fingers touched.
    pub gap: f32,
    /// Loudness of the matching sound, if one was needed.
    pub peak: Option<f32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    /// Fingers are together.
    Ready,
    /// Just snapped; waiting a moment, then for the fingers to part.
    Resting,
}

const MEMORY: Duration = Duration::from_millis(1000);
const HOLD: Duration = Duration::from_millis(400);
/// A slip takes one or two frames at 30 fps; this also allows for one lost to motion blur.
const MAX_RELEASE: Duration = Duration::from_millis(120);
/// How far the sound may be from the moment the fingers part.
const SOUND_MARGIN: Duration = Duration::from_millis(100);
const REST: Duration = Duration::from_millis(800);
/// The gap must grow by this much more than `contact` to count as released.
const RELEASE_MARGIN: f32 = 0.12;

pub struct SnapDetector {
    pub settings: Settings,
    /// False while there is no microphone. The movement alone then has to convince.
    pub has_sound: bool,
    poses: VecDeque<Pose>,
    sounds: VecDeque<(Instant, f32)>,
    /// Set after a snap until its rest is over and the fingers have parted.
    resting: Option<Instant>,
}

impl SnapDetector {
    pub fn new(settings: Settings) -> Self {
        Self {
            settings,
            has_sound: true,
            poses: VecDeque::new(),
            sounds: VecDeque::new(),
            resting: None,
        }
    }

    pub fn phase(&self) -> Phase {
        match (self.resting, self.poses.back()) {
            (Some(_), _) => Phase::Resting,
            (None, Some(p)) if p.gap <= self.settings.contact => Phase::Ready,
            _ => Phase::Idle,
        }
    }

    /// Reports a sharp sound. Order relative to `hand` does not matter.
    pub fn sound(&mut self, at: Instant, peak: f32) -> Option<Snap> {
        if peak < self.settings.min_peak || self.resting.is_some_and(|until| at < until) {
            return None;
        }
        // Pruned here too, in case no video arrives.
        self.sounds.retain(|s| at.saturating_duration_since(s.0) < MEMORY);
        self.sounds.push_back((at, peak));
        self.detect()
    }

    /// Reports the hand in one video frame, or that none was seen.
    pub fn hand(&mut self, pose: Option<Pose>, at: Instant) -> Option<Snap> {
        self.poses.retain(|p| at.saturating_duration_since(p.at) < MEMORY);
        self.sounds.retain(|s| at.saturating_duration_since(s.0) < MEMORY);
        if let Some(until) = self.resting {
            let parted = pose.is_none_or(|p| p.gap > self.settings.contact + RELEASE_MARGIN);
            if at < until || !parted {
                return None;
            }
            self.resting = None;
        }
        self.poses.push_back(pose?);
        self.detect()
    }

    fn detect(&mut self) -> Option<Snap> {
        let snap = self.find()?;
        self.poses.clear();
        self.sounds.clear();
        self.resting = Some(snap.at + REST);
        Some(snap)
    }

    fn find(&self) -> Option<Snap> {
        let touching = |p: &Pose| p.gap <= self.settings.contact;
        let last = self.poses.iter().rposition(touching)?;
        let contact = self.poses[last];
        let held: Vec<&Pose> = self
            .poses
            .iter()
            .take(last + 1)
            .filter(|p| touching(p) && contact.at - p.at <= HOLD)
            .collect();
        let released = self
            .poses
            .iter()
            .skip(last + 1)
            .find(|p| p.gap >= self.settings.contact + RELEASE_MARGIN)?;
        let took = released.at - contact.at;
        if held.len() < 2 || took > MAX_RELEASE {
            return None;
        }
        let gap = held.iter().map(|p| p.gap).fold(f32::INFINITY, f32::min);
        if !self.has_sound {
            let folded = self
                .poses
                .iter()
                .skip(last + 1)
                .any(|p| p.reach < contact.reach - 0.3 && p.at - contact.at <= MAX_RELEASE);
            let clear = held.len() >= 4 && took <= Duration::from_millis(80) && folded;
            return clear.then_some(Snap {
                at: released.at,
                gap,
                peak: None,
            });
        }
        // A hand that simply opens stretches the middle finger instead.
        if released.reach > contact.reach + 0.1 {
            return None;
        }
        let near = |at: Instant| at + SOUND_MARGIN >= contact.at && at <= released.at + SOUND_MARGIN;
        let &(at, peak) = self.sounds.iter().find(|s| near(s.0))?;
        Some(Snap {
            at,
            gap,
            peak: Some(peak),
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Gap and reach at a time in milliseconds after the fingers slip (negative: before).
    fn snapping(ms: f32) -> Option<(f32, f32)> {
        let t = (ms / 30.0).clamp(0.0, 1.0);
        (ms > -300.0).then_some((0.12 + 0.45 * t, 1.5 - 0.6 * t))
    }

    fn opening(ms: f32) -> Option<(f32, f32)> {
        let t = (ms / 60.0).clamp(0.0, 1.0);
        (ms > -300.0).then_some((0.12 + 0.8 * t, 1.5 + 0.4 * t))
    }

    pub(crate) struct Scene {
        pub detector: SnapDetector,
        start: Instant,
        pub found: Vec<Snap>,
    }

    impl Scene {
        pub(crate) fn new() -> Self {
            Self {
                detector: SnapDetector::new(Settings::default()),
                start: Instant::now(),
                found: Vec::new(),
            }
        }

        fn at(&self, ms: f32) -> Instant {
            self.start + Duration::from_micros((ms * 1000.0) as u64)
        }

        /// Plays 1.5 s of 30 fps video starting at `from`, with the fingers slipping a
        /// second in and sounds at the given offsets from that, heard 40 ms late.
        pub(crate) fn play(
            &mut self,
            from: f32,
            phase: f32,
            hand: fn(f32) -> Option<(f32, f32)>,
            sounds: &[f32],
        ) -> usize {
            let before = self.found.len();
            let mut events: Vec<(f32, Option<f32>)> = (0..45).map(|i| (i as f32 * 33.3 + phase, None)).collect();
            events.extend(sounds.iter().map(|s| (1000.0 + s + 40.0, Some(1000.0 + s))));
            events.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (ms, sound) in events {
                let snap = match sound {
                    Some(onset) => self.detector.sound(self.at(from + onset), 0.4),
                    None => {
                        let at = self.at(from + ms);
                        let pose = hand(ms - 1000.0).map(|(gap, reach)| Pose { at, gap, reach });
                        self.detector.hand(pose, at)
                    }
                };
                self.found.extend(snap);
            }
            self.found.len() - before
        }
    }

    #[test]
    fn snaps_are_found_once_wherever_the_frames_fall() {
        for phase in 0..33 {
            let mut scene = Scene::new();
            assert_eq!(scene.play(0.0, phase as f32, snapping, &[7.0]), 1, "phase {phase}");
            assert!((scene.found[0].gap - 0.12).abs() < 0.01 && scene.found[0].peak == Some(0.4));
            assert_eq!(scene.found[0].at, scene.at(1007.0));
        }
    }

    #[test]
    fn a_frame_lost_to_motion_blur_is_tolerated() {
        let blurred = |ms: f32| if (0.0..34.0).contains(&ms) { None } else { snapping(ms) };
        for phase in 0..33 {
            assert_eq!(
                Scene::new().play(0.0, phase as f32, blurred, &[7.0]),
                1,
                "phase {phase}"
            );
        }
    }

    #[test]
    fn echoes_and_repeated_sounds_do_not_trigger_twice() {
        let mut scene = Scene::new();
        assert_eq!(scene.play(0.0, 0.0, snapping, &[7.0, 30.0, 90.0, 250.0, 420.0]), 1);
        assert_eq!(
            scene.play(1500.0, 11.0, snapping, &[7.0]),
            1,
            "the next real snap must still work"
        );
    }

    #[test]
    fn other_things_do_not_trigger() {
        let nobody = |_: f32| None;
        let holding = |_: f32| Some((0.12, 1.5));
        let resting_hand = |_: f32| Some((0.9, 1.9));
        let slow = |ms: f32| {
            Some((
                0.12 + (ms / 600.0).clamp(0.0, 1.0) * 0.5,
                1.5 - (ms / 600.0).clamp(0.0, 1.0) * 0.6,
            ))
        };
        let typing: Vec<f32> = (0..12).map(|i| -900.0 + i as f32 * 120.0).collect();
        for (name, hand, sounds) in [
            ("noise with no hand", nobody as fn(f32) -> _, &typing[..]),
            ("noise while the fingers stay together", holding, &typing),
            ("noise with a relaxed hand", resting_hand, &typing),
            ("silent snap movement", snapping, &[]),
            ("snap movement, sound far too late", snapping, &[300.0]),
            ("snap movement, sound far too early", snapping, &[-250.0]),
            ("hand opening while something clicks", opening, &[7.0]),
            ("fingers sliding apart slowly while typing", slow, &typing),
        ] {
            assert_eq!(Scene::new().play(0.0, 5.0, hand, sounds), 0, "{name}");
        }
    }

    #[test]
    fn without_a_microphone_only_clear_movements_count() {
        for (hand, expected) in [(snapping as fn(f32) -> _, 1), (opening, 0)] {
            let mut scene = Scene::new();
            scene.detector.has_sound = false;
            assert_eq!(scene.play(0.0, 5.0, hand, &[]), expected);
        }
    }

    #[test]
    fn fingers_must_part_before_the_next_snap() {
        let mut scene = Scene::new();
        assert_eq!(scene.play(0.0, 0.0, snapping, &[7.0]), 1);
        assert_eq!(scene.detector.phase(), Phase::Resting);
        // Fingers back together before the rest ends, and kept there with noise around.
        assert_eq!(scene.play(1100.0, 0.0, |_| Some((0.1, 1.5)), &[-500.0, 0.0, 400.0]), 0);
        assert_eq!(scene.detector.phase(), Phase::Resting);
        scene.play(2600.0, 0.0, |_| Some((0.9, 1.9)), &[]);
        assert_eq!(scene.play(4100.0, 0.0, snapping, &[7.0]), 1);
    }

    #[test]
    fn a_pose_does_not_depend_on_distance_or_rotation() {
        let mut hand = [[0.0; 2]; 21];
        (hand[4], hand[5], hand[9], hand[12], hand[17]) = (
            [30.0, -100.0],
            [30.0, -95.0],
            [0.0, -100.0],
            [10.0, -150.0],
            [-50.0, -80.0],
        );
        let now = Instant::now();
        let a = Pose::new(&hand, now);
        let b = Pose::new(&hand.map(|[x, y]| [300.0 - y * 0.4, 200.0 + x * 0.4]), now);
        assert!((a.gap - b.gap).abs() < 1e-4 && (a.reach - b.reach).abs() < 1e-4);
        assert!((a.gap - 0.539).abs() < 0.01, "{a:?}");
    }
}
