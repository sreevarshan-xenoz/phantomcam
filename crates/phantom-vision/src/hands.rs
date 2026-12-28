//! MediaPipe palm detection and hand landmarks, ported from OpenCV Zoo.

use crate::{Model, VisionError, sample};
use phantom_core::Frame;
use std::path::Path;
use std::time::{Duration, Instant};

/// A detected palm, in frame pixels.
#[derive(Clone, Debug)]
pub struct Palm {
    /// Left, top, right, bottom.
    pub bbox: [f32; 4],
    pub landmarks: [[f32; 2]; 7],
    pub score: f32,
}

#[derive(Clone, Debug)]
pub struct HandObservation {
    pub frame_id: u64,
    pub captured_at: Instant,
    /// MediaPipe order (0 wrist, 4 thumb tip, 12 middle tip), in frame pixels.
    pub landmarks: [[f32; 2]; 21],
    pub confidence: f32,
    /// Probability of a right hand, assuming an unmirrored image.
    pub right: f32,
}

const PALM_SIZE: u32 = 192;
const SCORE_THRESHOLD: f32 = 0.6;
const NMS_IOU: f32 = 0.3;

pub struct HandDetector {
    model: Model,
    anchors: Vec<[f32; 2]>,
    input: Vec<f32>,
}

impl HandDetector {
    pub fn open(models: &Path) -> Result<Self, VisionError> {
        Ok(Self {
            model: Model::open(models, "palm")?,
            anchors: anchors(),
            input: vec![0.0; (PALM_SIZE * PALM_SIZE * 3) as usize],
        })
    }

    /// Palms found in `frame`, best first.
    pub fn run(&mut self, frame: &Frame) -> Result<Vec<Palm>, VisionError> {
        // Letterbox: fit the frame inside the square and centre it on black.
        let longest = frame.width.max(frame.height);
        let fit = |side: u32| (side * PALM_SIZE / longest).max(1);
        let (w, h) = (fit(frame.width), fit(frame.height));
        let (left, top) = ((PALM_SIZE - w) / 2, (PALM_SIZE - h) / 2);
        self.input.fill(0.0);
        for y in 0..h {
            for x in 0..w {
                let i = (((y + top) * PALM_SIZE + x + left) * 3) as usize;
                for (dst, v) in self.input[i..i + 3].iter_mut().zip(sample::resized(frame, x, y, w, h)) {
                    *dst = v / 255.0;
                }
            }
        }
        let outputs = self.model.run(&self.input)?;
        let scale = longest as f32;
        let bias = [left, top].map(|p| p as f32 * scale / PALM_SIZE as f32);
        Ok(decode(&outputs[0], &outputs[1], &self.anchors, scale, bias))
    }
}

fn anchors() -> Vec<[f32; 2]> {
    let mut anchors = Vec::with_capacity(2016);
    for (cells, per_cell) in [(24, 2), (12, 6)] {
        for y in 0..cells {
            for x in 0..cells {
                let centre = [x, y].map(|p| (p as f32 + 0.5) / cells as f32);
                anchors.extend(std::iter::repeat_n(centre, per_cell));
            }
        }
    }
    anchors
}

fn decode(boxes: &[f32], scores: &[f32], anchors: &[[f32; 2]], scale: f32, bias: [f32; 2]) -> Vec<Palm> {
    let mut palms: Vec<Palm> = boxes
        .as_chunks::<18>()
        .0
        .iter()
        .zip(scores)
        .zip(anchors)
        .filter_map(|((row, logit), anchor)| {
            let score = 1.0 / (1.0 + (-logit).exp());
            if score.is_nan() || score < SCORE_THRESHOLD {
                return None;
            }
            let point = |i: usize| [0, 1].map(|a| (row[i + a] / PALM_SIZE as f32 + anchor[a]) * scale - bias[a]);
            let centre = point(0);
            let half = [row[2], row[3]].map(|s| s / PALM_SIZE as f32 * scale / 2.0);
            Some(Palm {
                bbox: [
                    centre[0] - half[0],
                    centre[1] - half[1],
                    centre[0] + half[0],
                    centre[1] + half[1],
                ],
                landmarks: std::array::from_fn(|i| point(4 + i * 2)),
                score,
            })
        })
        .collect();
    palms.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut kept: Vec<Palm> = Vec::new();
    for palm in palms {
        if kept.iter().all(|k| iou(&k.bbox, &palm.bbox) <= NMS_IOU) {
            kept.push(palm);
        }
    }
    kept
}

fn iou(a: &[f32; 4], b: &[f32; 4]) -> f32 {
    let area = |r: &[f32; 4]| (r[2] - r[0]).max(0.0) * (r[3] - r[1]).max(0.0);
    let overlap = area(&[a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]);
    overlap / (area(a) + area(b) - overlap).max(f32::MIN_POSITIVE)
}

const HAND_SIZE: usize = 224;
const HAND_CONFIDENCE: f32 = 0.8;

/// Rotated square region of the frame that is fed to the landmark model.
struct Crop {
    centre: [f32; 2],
    /// Frame pixels per model pixel.
    scale: f32,
    cos: f32,
    sin: f32,
}

impl Crop {
    /// Turns the hand upright (wrist to middle finger base pointing up) and
    /// encloses it, using the reference's shift of -0.4 and enlargement of 3.
    fn from_palm(palm: &Palm) -> Self {
        let (wrist, middle) = (palm.landmarks[0], palm.landmarks[2]);
        let (dx, dy) = (middle[0] - wrist[0], middle[1] - wrist[1]);
        let length = dx.hypot(dy).max(f32::MIN_POSITIVE);
        // Rotation that maps the upright direction (0, -1) onto (dx, dy).
        let (cos, sin) = (-dy / length, dx / length);
        let upright = palm.landmarks.map(|[x, y]| [x * cos + y * sin, -x * sin + y * cos]);
        let min = |a: usize| upright.iter().map(|p| p[a]).fold(f32::INFINITY, f32::min);
        let max = |a: usize| upright.iter().map(|p| p[a]).fold(f32::NEG_INFINITY, f32::max);
        let (w, h) = (max(0) - min(0), max(1) - min(1));
        let (cx, cy) = ((min(0) + max(0)) / 2.0, (min(1) + max(1)) / 2.0 - 0.4 * h);
        Self {
            centre: [cx * cos - cy * sin, cx * sin + cy * cos],
            scale: w.max(h) * 3.0 / HAND_SIZE as f32,
            cos,
            sin,
        }
    }

    /// Model pixel position (relative to the crop's top left) to frame position.
    fn to_frame(&self, x: f32, y: f32) -> [f32; 2] {
        let half = HAND_SIZE as f32 / 2.0;
        let (x, y) = ((x - half) * self.scale, (y - half) * self.scale);
        [
            self.centre[0] + x * self.cos - y * self.sin,
            self.centre[1] + x * self.sin + y * self.cos,
        ]
    }
}

pub struct HandLandmarker {
    model: Model,
    input: Vec<f32>,
}

impl HandLandmarker {
    pub fn open(models: &Path) -> Result<Self, VisionError> {
        Ok(Self {
            model: Model::open(models, "hand")?,
            input: vec![0.0; HAND_SIZE * HAND_SIZE * 3],
        })
    }

    /// Landmarks for the hand at `palm`, or `None` if the model sees no hand there.
    pub fn run(&mut self, frame: &Frame, palm: &Palm) -> Result<Option<HandObservation>, VisionError> {
        let crop = Crop::from_palm(palm);
        for (i, rgb) in self.input.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let [x, y] = crop.to_frame((i % HAND_SIZE) as f32 + 0.5, (i / HAND_SIZE) as f32 + 0.5);
            for (dst, v) in rgb.iter_mut().zip(sample::bilinear(frame, x - 0.5, y - 0.5)) {
                *dst = v / 255.0;
            }
        }
        let outputs = self.model.run(&self.input)?;
        let confidence = outputs[1][0];
        if confidence.is_nan() || confidence < HAND_CONFIDENCE {
            return Ok(None);
        }
        Ok(Some(HandObservation {
            frame_id: frame.id,
            captured_at: frame.captured_at,
            landmarks: std::array::from_fn(|i| crop.to_frame(outputs[0][i * 3], outputs[0][i * 3 + 1])),
            confidence,
            right: outputs[2][0],
        }))
    }
}

/// Follows one hand. The slower palm search runs only while there is none to follow.
pub struct HandTracker {
    detector: HandDetector,
    landmarker: HandLandmarker,
    last: Option<HandObservation>,
    searched: Option<Instant>,
}

/// Pause between palm searches while no hand is in view, to save power.
const SEARCH_INTERVAL: Duration = Duration::from_millis(60);
/// Landmarks that correspond to the seven points of a detected palm.
const PALM_POINTS: [usize; 7] = [0, 5, 9, 13, 17, 1, 2];

impl HandTracker {
    pub fn open(models: &Path) -> Result<Self, VisionError> {
        Ok(Self {
            detector: HandDetector::open(models)?,
            landmarker: HandLandmarker::open(models)?,
            last: None,
            searched: None,
        })
    }

    pub fn update(&mut self, frame: &Frame) -> Result<Option<HandObservation>, VisionError> {
        if let Some(last) = self.last.take() {
            let palm = Palm {
                bbox: [0.0; 4],
                landmarks: PALM_POINTS.map(|i| last.landmarks[i]),
                score: 1.0,
            };
            self.last = self.landmarker.run(frame, &palm)?;
            // A lost hand is searched for at once.
            self.searched = None;
        }
        let due = self
            .searched
            .is_none_or(|t| frame.captured_at.saturating_duration_since(t) >= SEARCH_INTERVAL);
        if self.last.is_none() && due {
            self.searched = Some(frame.captured_at);
            if let Some(palm) = self.detector.run(frame)?.first() {
                self.last = self.landmarker.run(frame, palm)?;
            }
        }
        Ok(self.last.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_drops_low_scores_and_overlaps() {
        let row = |cx: f32| {
            let mut r = vec![0.0; 18];
            r[..4].copy_from_slice(&[cx, 0.0, 40.0, 40.0]);
            r
        };
        let boxes = [row(0.0), row(4.0), row(90.0), row(0.0), row(0.0)].concat();
        let palms = decode(
            &boxes,
            &[2.0, 3.0, 1.0, -3.0, f32::NAN],
            &[[0.25, 0.25]; 5],
            192.0,
            [0.0, 10.0],
        );
        assert_eq!(palms.len(), 2);
        assert_eq!(palms[0].bbox, [32.0, 18.0, 72.0, 58.0]);
        assert!(palms[0].score > palms[1].score);
    }

    #[test]
    fn crop_turns_a_sideways_hand_upright() {
        // Fingers point right: the wrist is left of the middle finger base.
        let mut landmarks = [[100.0, 100.0]; 7];
        landmarks[2] = [140.0, 100.0];
        landmarks[1] = [140.0, 90.0];
        landmarks[4] = [140.0, 110.0];
        let crop = Crop::from_palm(&Palm {
            bbox: [0.0; 4],
            landmarks,
            score: 1.0,
        });
        let (centre, up) = (crop.to_frame(112.0, 112.0), crop.to_frame(112.0, 12.0));
        assert!(
            (centre[0] - 136.0).abs() < 1e-3 && (centre[1] - 100.0).abs() < 1e-3,
            "{centre:?}"
        );
        assert!(up[0] > centre[0] && (up[1] - centre[1]).abs() < 1e-3);
    }
}
