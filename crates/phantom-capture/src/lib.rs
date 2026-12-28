//! Physical camera input, plus a clearly separate synthetic source for tests.

use nokhwa::Camera;
use nokhwa::utils::{
    ApiBackend, CameraFormat, CameraIndex, CameraInfo, FrameFormat, RequestedFormat, RequestedFormatType, Resolution,
};
use phantom_core::{Frame, Mailbox, color};
use std::sync::Arc;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

/// Name our own virtual camera registers under; never accepted as an input.
pub const VIRTUAL_CAMERA_NAME: &str = "PhantomCam";

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("camera: {0}")]
    Camera(#[from] nokhwa::NokhwaError),
    #[error("camera {0} not found")]
    NotFound(u32),
    #[error("camera {0} is PhantomCam's own output; using it would loop")]
    Feedback(u32),
    #[error("bad {format} frame: {reason}")]
    Decode { format: FrameFormat, reason: String },
    #[error("camera thread stopped unexpectedly")]
    ThreadDied,
}

pub trait CaptureSource {
    fn describe(&self) -> String;
    fn size(&self) -> (u32, u32);
    /// Blocks until the next frame.
    fn next_frame(&mut self) -> Result<Frame, CaptureError>;
}

pub fn devices() -> Result<Vec<CameraInfo>, CaptureError> {
    Ok(nokhwa::query(ApiBackend::Auto)?)
}

/// Formats a camera offers. Opens the device briefly, without streaming.
pub fn formats(index: u32) -> Result<Vec<CameraFormat>, CaptureError> {
    let request = RequestedFormat::with_formats(RequestedFormatType::None, SUPPORTED);
    let mut formats = Camera::new(CameraIndex::Index(index), request)?.compatible_camera_formats()?;
    formats.sort_by_key(|f| (f.format().to_string(), f.width(), f.height(), f.frame_rate()));
    Ok(formats)
}

const SUPPORTED: &[FrameFormat] = &[FrameFormat::MJPEG, FrameFormat::YUYV];

pub struct CameraSource {
    camera: Camera,
    format: CameraFormat,
    next_id: u64,
}

impl CameraSource {
    /// Opens the mode closest to the request; check `size()` for the result.
    pub fn open(index: u32, width: u32, height: u32, fps: u32) -> Result<Self, CaptureError> {
        let info = devices()?
            .into_iter()
            .find(|d| d.index().as_index().is_ok_and(|i| i == index))
            .ok_or(CaptureError::NotFound(index))?;
        if info.human_name().contains(VIRTUAL_CAMERA_NAME) {
            return Err(CaptureError::Feedback(index));
        }
        let wanted = CameraFormat::new(Resolution::new(width, height), FrameFormat::MJPEG, fps);
        let request = RequestedFormat::with_formats(RequestedFormatType::Closest(wanted), SUPPORTED);
        let mut camera = Camera::new(CameraIndex::Index(index), request)?;
        camera.open_stream()?;
        let format = camera.camera_format();
        Ok(Self {
            camera,
            format,
            next_id: 0,
        })
    }
}

impl CaptureSource for CameraSource {
    fn describe(&self) -> String {
        format!("camera: {} {}", self.camera.info().human_name(), self.format)
    }

    fn size(&self) -> (u32, u32) {
        (self.format.width(), self.format.height())
    }

    fn next_frame(&mut self) -> Result<Frame, CaptureError> {
        let raw = self.camera.frame_raw()?;
        let captured_at = Instant::now();
        let (width, height) = (self.format.width(), self.format.height());
        let rgba = decode(self.format.format(), &raw, width, height)?;
        self.next_id += 1;
        Ok(Frame::new(self.next_id, captured_at, width, height, rgba))
    }
}

impl Drop for CameraSource {
    fn drop(&mut self) {
        let _ = self.camera.stop_stream();
    }
}

fn decode(format: FrameFormat, raw: &[u8], width: u32, height: u32) -> Result<Vec<u8>, CaptureError> {
    let bad = |reason: String| CaptureError::Decode { format, reason };
    match format {
        FrameFormat::MJPEG => {
            let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
            let mut decoder = JpegDecoder::new_with_options(ZCursor::new(raw), options);
            let pixels = decoder.decode().map_err(|e| bad(e.to_string()))?;
            let got = decoder.dimensions();
            if got != Some((width as usize, height as usize)) {
                return Err(bad(format!("expected {width}x{height}, got {got:?}")));
            }
            Ok(pixels)
        }
        FrameFormat::YUYV => color::yuyv_to_rgba(raw, width, height, width as usize * 2)
            .ok_or_else(|| bad(format!("{} bytes for {width}x{height}", raw.len()))),
        _ => Err(bad("unsupported format".into())),
    }
}

/// Generated moving gradient, paced at `fps`. For tests and offline benchmarks only.
pub struct SyntheticSource {
    size: (u32, u32),
    interval: Duration,
    next_at: Instant,
    next_id: u64,
}

impl SyntheticSource {
    pub fn new(width: u32, height: u32, fps: u32) -> Self {
        Self {
            size: (width, height),
            interval: Duration::from_secs(1) / fps.max(1),
            next_at: Instant::now(),
            next_id: 0,
        }
    }
}

impl CaptureSource for SyntheticSource {
    fn describe(&self) -> String {
        format!("SYNTHETIC (not a camera) {}x{}", self.size.0, self.size.1)
    }

    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn next_frame(&mut self) -> Result<Frame, CaptureError> {
        std::thread::sleep(self.next_at.saturating_duration_since(Instant::now()));
        self.next_at = Instant::now().max(self.next_at) + self.interval;
        self.next_id += 1;
        let (w, h) = self.size;
        let shift = self.next_id as u32 * 4;
        let rgba = (0..h)
            .flat_map(|y| (0..w).flat_map(move |x| [(x + shift) as u8, y as u8, 128, 255]))
            .collect();
        Ok(Frame::new(self.next_id, Instant::now(), w, h, rgba))
    }
}

/// Runs a source on its own thread, keeping only the newest frame.
/// Dropping it stops the thread and releases the device.
pub struct CaptureThread {
    pub frames: Arc<Mailbox<Frame>>,
    pub description: String,
    pub size: (u32, u32),
    thread: Option<JoinHandle<Result<(), CaptureError>>>,
}

impl CaptureThread {
    /// `open` runs on the capture thread, which owns the device throughout.
    pub fn start<S: CaptureSource>(
        open: impl FnOnce() -> Result<S, CaptureError> + Send + 'static,
    ) -> Result<Self, CaptureError> {
        let frames = Arc::new(Mailbox::default());
        let out = frames.clone();
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let result = (|| {
                let mut source = open()?;
                let _ = tx.send((source.describe(), source.size()));
                // Webcams often send a truncated first JPEG, so tolerate a few bad frames.
                let mut bad_in_a_row = 0;
                while !out.is_closed() {
                    match source.next_frame() {
                        Ok(frame) => {
                            bad_in_a_row = 0;
                            out.put(frame);
                        }
                        Err(CaptureError::Decode { .. }) if bad_in_a_row < 10 => bad_in_a_row += 1,
                        Err(e) => return Err(e),
                    }
                }
                Ok(())
            })();
            out.close();
            result
        });
        match rx.recv() {
            Ok((description, size)) => Ok(Self {
                frames,
                description,
                size,
                thread: Some(thread),
            }),
            Err(_) => Err(join(thread).err().unwrap_or(CaptureError::ThreadDied)),
        }
    }

    /// Stops capture and returns the error that ended it, if any.
    pub fn stop(mut self) -> Result<(), CaptureError> {
        self.frames.close();
        self.thread.take().map_or(Ok(()), join)
    }
}

fn join(thread: JoinHandle<Result<(), CaptureError>>) -> Result<(), CaptureError> {
    thread.join().unwrap_or(Err(CaptureError::ThreadDied))
}

impl Drop for CaptureThread {
    fn drop(&mut self) {
        self.frames.close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrupt_input_is_an_error() {
        assert!(decode(FrameFormat::MJPEG, b"not a jpeg", 4, 4).is_err());
        assert!(decode(FrameFormat::MJPEG, &[], 4, 4).is_err());
        assert!(decode(FrameFormat::YUYV, &[0; 10], 4, 4).is_err());
        assert!(decode(FrameFormat::NV12, &[0; 64], 4, 4).is_err());
    }

    #[test]
    fn thread_delivers_increasing_frames_and_stops() {
        let capture = CaptureThread::start(|| Ok(SyntheticSource::new(16, 8, 200))).unwrap();
        let mut last = None;
        for _ in 0..5 {
            let f = capture.frames.take(Duration::from_secs(2)).unwrap();
            assert!(last.is_none_or(|(id, at)| f.id > id && f.captured_at > at));
            last = Some((f.id, f.captured_at));
        }
        capture.stop().unwrap();
    }

    #[test]
    fn open_failure_reaches_the_caller() {
        let r = CaptureThread::start(|| Err::<SyntheticSource, _>(CaptureError::NotFound(9)));
        assert!(matches!(r, Err(CaptureError::NotFound(9))));
    }
}
