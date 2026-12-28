use crate::VisionError;
use ort::session::Session;
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(Clone, Debug, serde::Deserialize)]
pub struct Manifest {
    #[serde(rename = "model")]
    pub models: Vec<ModelInfo>,
}

#[derive(Clone, Debug, serde::Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub file: String,
    pub source: String,
    pub license: String,
    pub bytes: u64,
    pub sha256: String,
    pub input: TensorInfo,
    pub outputs: Vec<TensorInfo>,
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
pub struct TensorInfo {
    pub name: String,
    pub shape: Vec<i64>,
}

impl Manifest {
    pub fn load(dir: &Path) -> Result<Self, VisionError> {
        let path = dir.join("manifest.toml");
        let text = std::fs::read_to_string(&path).map_err(|e| VisionError::Missing(path.display().to_string(), e))?;
        toml::from_str(&text).map_err(|e| VisionError::Manifest(e.to_string()))
    }

    pub fn get(&self, id: &str) -> Result<&ModelInfo, VisionError> {
        self.models
            .iter()
            .find(|m| m.id == id)
            .ok_or_else(|| VisionError::Manifest(format!("no model {id:?}")))
    }
}

impl ModelInfo {
    /// Reads the file and returns its bytes only if they are the pinned ones.
    pub fn verify(&self, dir: &Path) -> Result<Vec<u8>, VisionError> {
        let bytes = std::fs::read(dir.join(&self.file)).map_err(|e| VisionError::Missing(self.file.clone(), e))?;
        let hash: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
        if bytes.len() as u64 != self.bytes || hash != self.sha256 {
            return Err(VisionError::Corrupt(self.file.clone()));
        }
        Ok(bytes)
    }

    pub(crate) fn check_tensors(&self, session: &Session) -> Result<(), VisionError> {
        let describe = |outlets: &[ort::value::Outlet]| -> Vec<TensorInfo> {
            outlets
                .iter()
                .map(|o| TensorInfo {
                    name: o.name().to_owned(),
                    // Anything that is not a float tensor gets a shape no manifest entry has.
                    shape: match o.dtype().tensor_type() {
                        Some(ort::value::TensorElementType::Float32) => {
                            o.dtype().tensor_shape().map(|s| s.to_vec()).unwrap_or_default()
                        }
                        _ => Vec::new(),
                    },
                })
                .collect()
        };
        let (inputs, outputs) = (describe(session.inputs()), describe(session.outputs()));
        if inputs != [self.input.clone()] || outputs != self.outputs {
            return Err(VisionError::Mismatch(
                self.file.clone(),
                format!("{inputs:?} -> {outputs:?}"),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_manifest_parses() {
        let m = Manifest::load(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../models"))).unwrap();
        for id in ["palm", "hand", "person"] {
            assert_eq!(m.get(id).unwrap().sha256.len(), 64);
        }
        assert!(m.get("nope").is_err());
    }

    #[test]
    fn missing_and_altered_files_are_refused() {
        let dir = std::env::temp_dir().join(format!("phantomcam-manifest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tensor = TensorInfo {
            name: "x".into(),
            shape: vec![1],
        };
        let info = ModelInfo {
            id: "a".into(),
            file: "a.onnx".into(),
            source: String::new(),
            license: String::new(),
            bytes: 5,
            sha256: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824".into(),
            input: tensor.clone(),
            outputs: vec![tensor],
        };
        assert!(matches!(info.verify(&dir), Err(VisionError::Missing(..))));
        std::fs::write(dir.join("a.onnx"), "hello").unwrap();
        assert_eq!(info.verify(&dir).unwrap(), b"hello");
        std::fs::write(dir.join("a.onnx"), "hellp").unwrap();
        assert!(matches!(info.verify(&dir), Err(VisionError::Corrupt(_))));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
