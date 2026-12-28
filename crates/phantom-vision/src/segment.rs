use crate::{Model, VisionError, sample};
use phantom_core::{AlphaMask, Frame};
use std::path::Path;

/// PP-HumanSeg.
pub struct PersonSegmenter {
    model: Model,
    input: Vec<f32>,
}

const SIZE: u32 = 192;
const PIXELS: usize = (SIZE * SIZE) as usize;

impl PersonSegmenter {
    pub fn open(models: &Path) -> Result<Self, VisionError> {
        Ok(Self {
            model: Model::open(models, "person")?,
            input: vec![0.0; PIXELS * 3],
        })
    }

    pub fn run(&mut self, frame: &Frame) -> Result<AlphaMask, VisionError> {
        for i in 0..PIXELS {
            let rgb = sample::resized(frame, i as u32 % SIZE, i as u32 / SIZE, SIZE, SIZE);
            for (c, value) in rgb.into_iter().enumerate() {
                self.input[c * PIXELS + i] = value / 127.5 - 1.0;
            }
        }
        // Two softmaxed channels: background, then person.
        let values = self.model.run(&self.input)?.swap_remove(0).split_off(PIXELS);
        Ok(AlphaMask {
            frame_id: frame.id,
            width: SIZE,
            height: SIZE,
            values,
        })
    }
}
