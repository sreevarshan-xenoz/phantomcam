//! The empty-room picture that replaces the person.

use crate::sample;
use phantom_core::{AlphaMask, Frame, ROOM_TOLERANCE};
use std::time::Duration;

/// Grows the person area by `radius` mask pixels, so soft or late edges stay covered.
pub fn expand(mask: &mut AlphaMask, radius: usize) {
    let (w, h) = (mask.width as usize, mask.height as usize);
    let source = mask.values.clone();
    for y in 0..h {
        for x in 0..w {
            let row = &source[y * w + x.saturating_sub(radius)..y * w + (x + radius + 1).min(w)];
            mask.values[y * w + x] = row.iter().copied().fold(0.0, f32::max);
        }
    }
    let source = mask.values.clone();
    for y in 0..h {
        for x in 0..w {
            let rows = y.saturating_sub(radius)..(y + radius + 1).min(h);
            mask.values[y * w + x] = rows.map(|r| source[r * w + x]).fold(0.0, f32::max);
        }
    }
}

/// Points per side at which a live frame is compared with the room.
const GRID: u32 = 64;

/// The room without anyone in it.
pub struct Room {
    pub frame: Frame,
    grid: Vec<[f32; 3]>,
}

#[derive(Clone, Copy, Debug)]
pub struct RoomMatch {
    /// Brightness change per channel since calibration, from auto exposure or lighting.
    pub gain: [f32; 3],
    /// Share of the visible background that no longer looks like the room.
    pub changed: f32,
}

fn grid(frame: &Frame) -> Vec<[f32; 3]> {
    (0..GRID * GRID)
        .map(|i| sample::resized(frame, i % GRID, i / GRID, GRID, GRID).map(|v| v / 255.0))
        .collect()
}

impl Room {
    fn new(frame: Frame) -> Self {
        Self {
            grid: grid(&frame),
            frame,
        }
    }

    /// Compares the background of `frame` with the room. `None` if the person
    /// covers so much that there is nothing to judge by.
    pub fn compare(&self, frame: &Frame, mask: &AlphaMask) -> Option<RoomMatch> {
        let live = grid(frame);
        let background: Vec<usize> = (0..live.len())
            .filter(|&i| {
                let at = |p: usize, side: u32| (p * 2 + 1) * side as usize / (GRID as usize * 2);
                let (x, y) = (at(i % GRID as usize, mask.width), at(i / GRID as usize, mask.height));
                mask.values[y * mask.width as usize + x] < 0.1
            })
            .collect();
        if background.len() < live.len() / 20 {
            return None;
        }
        let gain = std::array::from_fn(|c| {
            // Very dark and nearly clipped pixels say little about brightness.
            let usable = |&&i: &&usize| (0.1..0.9).contains(&self.grid[i][c]);
            let mut ratios: Vec<f32> = background
                .iter()
                .filter(usable)
                .map(|&i| live[i][c] / self.grid[i][c])
                .collect();
            if ratios.len() < 50 {
                return 1.0;
            }
            let middle = ratios.len() / 2;
            ratios.select_nth_unstable_by(middle, f32::total_cmp).1.clamp(0.6, 1.6)
        });
        let differs =
            |&&i: &&usize| (0..3).any(|c| (live[i][c] - (self.grid[i][c] * gain[c]).min(1.0)).abs() > ROOM_TOLERANCE);
        let changed = background.iter().filter(differs).count() as f32 / background.len() as f32;
        Some(RoomMatch { gain, changed })
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum CalibrationError {
    #[error("someone is in view; the room must be empty")]
    PersonVisible,
    #[error("the camera or the room moved; keep both still")]
    Motion,
}

const SAMPLES: usize = 15;
const SPACING: Duration = Duration::from_millis(160);

/// Collects about 2.5 s of the empty room and combines it with a per-pixel median.
pub struct Calibration {
    samples: Vec<Frame>,
    first: Option<Room>,
    ignore_person: bool,
}

impl Calibration {
    /// `ignore_person` is for rooms where the model mistakes furniture for a person.
    pub fn new(ignore_person: bool) -> Self {
        Self {
            samples: Vec::new(),
            first: None,
            ignore_person,
        }
    }

    pub fn progress(&self) -> f32 {
        self.samples.len() as f32 / SAMPLES as f32
    }

    /// Offers a frame with its own mask. Returns the room once there is enough.
    pub fn add(&mut self, frame: &Frame, mask: &AlphaMask) -> Result<Option<Room>, CalibrationError> {
        if self
            .samples
            .last()
            .is_some_and(|last| frame.captured_at.saturating_duration_since(last.captured_at) < SPACING)
        {
            return Ok(None);
        }
        let person = mask.values.iter().filter(|&&v| v > 0.5).count() as f32 / mask.values.len() as f32;
        if person > 0.02 && !self.ignore_person {
            return Err(CalibrationError::PersonVisible);
        }
        let everywhere = AlphaMask {
            values: vec![0.0; mask.values.len()],
            ..*mask
        };
        let first = self.first.get_or_insert_with(|| Room::new(frame.clone()));
        if first.compare(frame, &everywhere).is_none_or(|m| m.changed > 0.1) {
            return Err(CalibrationError::Motion);
        }
        self.samples.push(frame.clone());
        if self.samples.len() < SAMPLES {
            return Ok(None);
        }
        let mut room = frame.clone();
        for (i, out) in room.rgba.iter_mut().enumerate() {
            let mut values: [u8; SAMPLES] = std::array::from_fn(|s| self.samples[s].rgba[i]);
            *out = *values.select_nth_unstable(SAMPLES / 2).1;
        }
        Ok(Some(Room::new(room)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn mask(person: impl Fn(u32, u32) -> bool) -> AlphaMask {
        let values = (0..192 * 192).map(|i| person(i % 192, i / 192) as u8 as f32).collect();
        AlphaMask {
            frame_id: 1,
            width: 192,
            height: 192,
            values,
        }
    }

    fn frame(ms: u64, color: impl Fn(u32, u32) -> [u8; 3]) -> Frame {
        let rgba = (0..128 * 96).flat_map(|i| {
            let [r, g, b] = color(i % 128, i / 128);
            [r, g, b, 255]
        });
        Frame::new(1, Instant::now() + Duration::from_millis(ms), 128, 96, rgba.collect()).unwrap()
    }

    fn wall(x: u32, y: u32) -> [u8; 3] {
        [60 + x as u8, 60 + y as u8, 120]
    }

    #[test]
    fn expand_grows_in_every_direction_and_stays_in_bounds() {
        let mut m = mask(|x, y| (x, y) == (10, 10) || (x, y) == (0, 191));
        expand(&mut m, 3);
        let at = |x: usize, y: usize| m.values[y * 192 + x];
        assert_eq!((at(7, 7), at(13, 13), at(6, 10), at(10, 14)), (1.0, 1.0, 0.0, 0.0));
        assert_eq!((at(3, 188), at(4, 191)), (1.0, 0.0));
    }

    #[test]
    fn calibration_removes_brief_disturbances() {
        let mut calibration = Calibration::new(false);
        let mut room = None;
        for i in 0..SAMPLES as u64 {
            // A speck crosses the picture, somewhere else each time.
            let speck = |x, y| {
                if x / 4 == i as u32 && y < 4 {
                    [255; 3]
                } else {
                    wall(x, y)
                }
            };
            assert!(room.is_none());
            room = calibration.add(&frame(i * 200, speck), &mask(|_, _| false)).unwrap();
        }
        assert!(room.unwrap().frame.rgba == frame(0, wall).rgba);
    }

    #[test]
    fn calibration_refuses_people_and_motion() {
        let person = mask(|x, _| x < 40);
        assert_eq!(
            Calibration::new(false).add(&frame(0, wall), &person).err(),
            Some(CalibrationError::PersonVisible)
        );
        assert!(Calibration::new(true).add(&frame(0, wall), &person).is_ok());
        let mut moved = Calibration::new(false);
        moved.add(&frame(0, wall), &mask(|_, _| false)).unwrap();
        let shifted = frame(200, |x, y| wall((x + 50) % 128, y));
        assert_eq!(
            moved.add(&shifted, &mask(|_, _| false)).err(),
            Some(CalibrationError::Motion)
        );
    }

    #[test]
    fn compare_finds_exposure_change_and_ignores_the_person() {
        let room = Room::new(frame(0, wall));
        let dimmer = |x, y| {
            if x < 64 {
                [250, 0, 250]
            } else {
                wall(x, y).map(|v| (v as f32 * 0.8) as u8)
            }
        };
        let m = room.compare(&frame(0, dimmer), &mask(|x, _| x < 100)).unwrap();
        assert!(m.gain.iter().all(|g| (g - 0.8).abs() < 0.02), "{m:?}");
        assert_eq!(m.changed, 0.0);
        assert!(
            room.compare(&frame(0, |x, y| wall(127 - x, y)), &mask(|_, _| false))
                .unwrap()
                .changed
                > 0.4
        );
        assert!(room.compare(&frame(0, wall), &mask(|_, _| true)).is_none());
    }
}
