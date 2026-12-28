use crate::{Phase, Pose, Settings, Snap, SnapDetector};
use std::time::{Duration, Instant};

/// Listens to the room, then watches a few snaps, and derives [`Settings`] from them.
pub struct SnapCalibration {
    detector: SnapDetector,
    quiet_until: Instant,
    /// Loudest sharp sound while nobody was snapping.
    ambient: f32,
    snaps: Vec<Snap>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct TooNoisy;

const LISTEN: Duration = Duration::from_secs(3);
/// More forgiving than normal use, to catch snaps the defaults would miss.
const LOOSE: Settings = Settings {
    contact: 0.42,
    min_peak: 0.02,
};

impl SnapCalibration {
    pub const SNAPS: usize = 6;

    pub fn new(now: Instant, has_sound: bool) -> Self {
        let mut detector = SnapDetector::new(LOOSE);
        detector.has_sound = has_sound;
        Self {
            detector,
            quiet_until: now + LISTEN,
            ambient: 0.0,
            snaps: Vec::new(),
        }
    }

    /// Snaps seen so far, or `None` while still listening to the room.
    pub fn progress(&self, now: Instant) -> Option<usize> {
        (now >= self.quiet_until).then_some(self.snaps.len())
    }

    pub fn phase(&self) -> Phase {
        self.detector.phase()
    }

    pub fn sound(&mut self, at: Instant, peak: f32) -> Option<Result<Settings, TooNoisy>> {
        if at < self.quiet_until {
            self.ambient = self.ambient.max(peak);
            return None;
        }
        let snap = self.detector.sound(at, peak)?;
        self.add(snap)
    }

    pub fn hand(&mut self, pose: Option<Pose>, at: Instant) -> Option<Result<Settings, TooNoisy>> {
        if at < self.quiet_until {
            return None;
        }
        let snap = self.detector.hand(pose, at)?;
        self.add(snap)
    }

    fn add(&mut self, snap: Snap) -> Option<Result<Settings, TooNoisy>> {
        self.snaps.push(snap);
        if self.snaps.len() < Self::SNAPS {
            return None;
        }
        let widest = self.snaps.iter().map(|s| s.gap).fold(0.0, f32::max);
        let contact = (widest * 1.3).clamp(0.2, LOOSE.contact);
        if !self.detector.has_sound {
            return Some(Ok(Settings {
                contact,
                ..Settings::default()
            }));
        }
        let quietest = self.snaps.iter().filter_map(|s| s.peak).fold(1.0, f32::min);
        // Between the room's noise and the quietest snap, with room for a softer one.
        let min_peak = (quietest * 0.5).max(self.ambient * 1.2).max(LOOSE.min_peak);
        Some(if min_peak > quietest * 0.9 {
            Err(TooNoisy)
        } else {
            Ok(Settings { contact, min_peak })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calibrate(ambient: f32, gap: f32, peak: f32) -> Option<Result<Settings, TooNoisy>> {
        let start = Instant::now();
        let ms = |t: u64| start + Duration::from_millis(t);
        let mut c = SnapCalibration::new(start, true);
        assert_eq!(c.sound(ms(1000), ambient), None);
        assert_eq!(c.progress(ms(2000)), None);
        for n in 0..SnapCalibration::SNAPS as u64 {
            let from = 3000 + n * 1500;
            assert_eq!(c.progress(ms(from)), Some(n as usize));
            for i in 0..30 {
                let (t, slipped) = (from + i * 33, i >= 25);
                let pose = Pose {
                    at: ms(t),
                    gap: if i < 5 {
                        0.9
                    } else if slipped {
                        0.7
                    } else {
                        gap
                    },
                    reach: if slipped { 0.9 } else { 1.5 },
                };
                assert_eq!(c.hand(Some(pose), ms(t)), None);
            }
            if let Some(result) = c.sound(ms(from + 25 * 33), peak) {
                return Some(result);
            }
        }
        None
    }

    #[test]
    fn settings_follow_the_person() {
        let soft = calibrate(0.01, 0.38, 0.06).unwrap().unwrap();
        assert!(
            (soft.contact - 0.42).abs() < 1e-6 && (soft.min_peak - 0.03).abs() < 1e-6,
            "{soft:?}"
        );
        let loud = calibrate(0.1, 0.1, 0.8).unwrap().unwrap();
        assert!(
            (loud.contact - 0.2).abs() < 1e-6 && (loud.min_peak - 0.4).abs() < 1e-6,
            "{loud:?}"
        );
    }

    #[test]
    fn a_room_as_loud_as_the_snaps_is_reported() {
        assert_eq!(calibrate(0.3, 0.1, 0.3), Some(Err(TooNoisy)));
    }
}
