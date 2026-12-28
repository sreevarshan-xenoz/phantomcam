//! Virtual camera sinks.

use phantom_core::{Frame, color};
use std::io;

#[derive(Debug, thiserror::Error)]
pub enum OutputError {
    #[error("{path}: {source}")]
    Open { path: String, source: io::Error },
    #[error("{0} is not a v4l2loopback output device")]
    NotLoopback(String),
    #[error("device would not accept {width}x{height} YUYV")]
    Format { width: u32, height: u32 },
    #[error("frame is {got:?}, output was opened as {want:?}")]
    Size { got: (u32, u32), want: (u32, u32) },
    #[error("write failed: {0}")]
    Write(#[from] io::Error),
    #[error("no virtual camera backend is implemented for this OS yet")]
    Unsupported,
}

pub trait VirtualCameraSink: Send {
    fn send(&mut self, frame: &Frame) -> Result<(), OutputError>;
}

/// Writes YUYV frames to `W`. The device is one `W`; tests use a `Vec`.
struct YuyvWriter<W> {
    writer: W,
    size: (u32, u32),
    buffer: Vec<u8>,
}

impl<W: io::Write + Send> VirtualCameraSink for YuyvWriter<W> {
    fn send(&mut self, frame: &Frame) -> Result<(), OutputError> {
        let got = (frame.width, frame.height);
        if got != self.size {
            return Err(OutputError::Size { got, want: self.size });
        }
        if !color::rgba_to_yuyv(&frame.rgba, frame.width, frame.height, &mut self.buffer) {
            return Err(OutputError::Format {
                width: frame.width,
                height: frame.height,
            });
        }
        // One write is one frame, so a short write cannot be resumed.
        let n = self.writer.write(&self.buffer)?;
        if n != self.buffer.len() {
            return Err(OutputError::Write(io::ErrorKind::WriteZero.into()));
        }
        Ok(())
    }
}

/// Does all the work of an output but throws the result away, for benchmarks.
pub fn discard(width: u32, height: u32) -> Box<dyn VirtualCameraSink> {
    Box::new(YuyvWriter {
        writer: io::sink(),
        size: (width, height),
        buffer: Vec::new(),
    })
}

/// Opens a virtual camera. On Linux `path` is a v4l2loopback device node.
#[cfg(target_os = "linux")]
pub fn open(path: &str, width: u32, height: u32, fps: u32) -> Result<Box<dyn VirtualCameraSink>, OutputError> {
    use v4l::video::Output;
    use v4l::video::output::Parameters;
    use v4l::{Device, Format, FourCC};

    let device = Device::with_path(path).map_err(|source| OutputError::Open {
        path: path.into(),
        source,
    })?;
    // Refuse anything else, so a wrong path can never touch a physical camera.
    let caps = device.query_caps().map_err(|source| OutputError::Open {
        path: path.into(),
        source,
    })?;
    if caps.driver != "v4l2 loopback" {
        return Err(OutputError::NotLoopback(path.into()));
    }
    let yuyv = FourCC::new(b"YUYV");
    let set = Output::set_format(&device, &Format::new(width, height, yuyv))?;
    if (set.width, set.height, set.fourcc) != (width, height, yuyv) || set.stride != width * 2 {
        return Err(OutputError::Format { width, height });
    }
    Output::set_params(&device, &Parameters::with_fps(fps))?;
    Ok(Box::new(YuyvWriter {
        writer: device,
        size: (width, height),
        buffer: Vec::new(),
    }))
}

#[cfg(not(target_os = "linux"))]
pub fn open(_: &str, _: u32, _: u32, _: u32) -> Result<Box<dyn VirtualCameraSink>, OutputError> {
    Err(OutputError::Unsupported)
}

/// v4l2loopback device nodes, as (path, name).
#[cfg(target_os = "linux")]
pub fn devices() -> Vec<(String, String)> {
    v4l::context::enum_devices()
        .into_iter()
        .filter_map(|node| {
            let path = node.path().to_str()?.to_owned();
            let caps = v4l::Device::with_path(&path).ok()?.query_caps().ok()?;
            (caps.driver == "v4l2 loopback").then_some((path, caps.card))
        })
        .collect()
}

#[cfg(not(target_os = "linux"))]
pub fn devices() -> Vec<(String, String)> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn frame(width: u32, height: u32) -> Frame {
        Frame::new(
            0,
            Instant::now(),
            width,
            height,
            vec![255; (width * height * 4) as usize],
        )
        .unwrap()
    }

    #[test]
    fn writes_one_yuyv_frame_per_send() {
        let mut sink = YuyvWriter {
            writer: Vec::new(),
            size: (4, 2),
            buffer: Vec::new(),
        };
        sink.send(&frame(4, 2)).unwrap();
        sink.send(&frame(4, 2)).unwrap();
        assert_eq!(sink.writer.len(), 2 * 4 * 2 * 2);
        assert_eq!(sink.writer[..4], [235, 128, 235, 128]);
    }

    #[test]
    fn wrong_size_and_disconnect_are_errors() {
        struct Gone;
        impl io::Write for Gone {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::NotConnected.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut sink = YuyvWriter {
            writer: Gone,
            size: (4, 2),
            buffer: Vec::new(),
        };
        assert!(matches!(sink.send(&frame(2, 2)), Err(OutputError::Size { .. })));
        assert!(matches!(sink.send(&frame(4, 2)), Err(OutputError::Write(_))));
    }

    #[test]
    fn odd_width_is_an_error_not_garbage() {
        let mut sink = YuyvWriter {
            writer: Vec::new(),
            size: (3, 2),
            buffer: Vec::new(),
        };
        assert!(matches!(sink.send(&frame(3, 2)), Err(OutputError::Format { .. })));
        assert!(sink.writer.is_empty());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn missing_device_is_reported() {
        assert!(matches!(
            open("/dev/video-none", 4, 2, 30),
            Err(OutputError::Open { .. })
        ));
    }
}
