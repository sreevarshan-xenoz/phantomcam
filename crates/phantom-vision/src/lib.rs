//! ONNX inference: person segmentation and hand landmarks. CPU only for now.

mod background;
mod hands;
mod manifest;
mod sample;
mod segment;

pub use background::{Calibration, CalibrationError, Room, RoomMatch, expand};
pub use hands::{HandDetector, HandLandmarker, HandObservation, HandTracker, Palm};
pub use manifest::{Manifest, ModelInfo};
pub use segment::PersonSegmenter;

use ort::environment::{Environment, GlobalThreadPoolOptions};
use ort::session::Session;
use ort::value::TensorRef;
use std::path::Path;
use std::sync::OnceLock;

#[derive(Debug, thiserror::Error)]
pub enum VisionError {
    #[error("{0}: {1} (run tools/fetch-assets.sh to install the models)")]
    Missing(String, std::io::Error),
    #[error("{0}: wrong size or SHA-256; the file is damaged or not the pinned version")]
    Corrupt(String),
    #[error("{0}: model tensors do not match the manifest: {1}")]
    Mismatch(String, String),
    #[error("bad model manifest: {0}")]
    Manifest(String),
    #[error("inference: {0}")]
    Ort(#[from] ort::Error),
}

/// Inference threads shared by every model, so games and calls keep their cores.
const THREADS: usize = 4;

/// One ONNX Runtime environment per process, with its telemetry switched off.
fn environment() -> Result<&'static Environment, VisionError> {
    static ENV: OnceLock<ort::Result<Environment>> = OnceLock::new();
    let build = || {
        let pool = GlobalThreadPoolOptions::default()
            .with_intra_threads(THREADS)?
            .with_spin_control(false)?;
        ort::init().with_telemetry(false).with_global_thread_pool(pool).build()
    };
    ENV.get_or_init(build)
        .as_ref()
        .map_err(|e| VisionError::Ort(ort::Error::new(e.to_string())))
}

/// A verified model with a single input.
struct Model {
    session: Session,
    input: String,
    shape: Vec<i64>,
    outputs: Vec<String>,
}

impl Model {
    fn open(dir: &Path, id: &str) -> Result<Self, VisionError> {
        let manifest = Manifest::load(dir)?;
        let info = manifest.get(id)?;
        let bytes = info.verify(dir)?;
        let session = Session::builder(environment()?)?.commit_from_memory(&bytes)?;
        info.check_tensors(&session)?;
        Ok(Self {
            session,
            input: info.input.name.clone(),
            shape: info.input.shape.clone(),
            outputs: info.outputs.iter().map(|o| o.name.clone()).collect(),
        })
    }

    /// Runs the model and returns its outputs in manifest order.
    fn run(&mut self, input: &[f32]) -> Result<Vec<Vec<f32>>, VisionError> {
        let tensor = TensorRef::from_array_view((self.shape.clone(), input))?;
        let outputs = self.session.run(ort::inputs![self.input.as_str() => tensor])?;
        self.outputs
            .iter()
            .map(|name| Ok(outputs[name.as_str()].try_extract_tensor::<f32>()?.1.to_vec()))
            .collect()
    }
}

/// Opens one model, checking its hash and tensor metadata.
pub fn verify(dir: &Path, id: &str) -> Result<(), VisionError> {
    Model::open(dir, id).map(drop)
}
