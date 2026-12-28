//! Physical camera input, plus a clearly separate synthetic source for tests.

use nokhwa::Camera;
use nokhwa::utils::{
    ApiBackend, CameraFormat, CameraIndex, CameraInfo, FrameFormat, RequestedFormat, RequestedFormatType, Resolution,
};
use phantom_core::{BadFrame, Frame, Mailbox, color, join_within};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

/// Whether a device is a virtual camera, which could be our own output looping back.
/// The driver identifies these on Linux whatever they are named; elsewhere only the name can.
fn is_virtual(info: &CameraInfo) -> bool {
    info.description() == "v4l2 loopback" || info.human_name().contains("PhantomCam")
}

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("camera: {0}")]
    Camera(#[from] nokhwa::NokhwaError),
    #[error("camera {0} not found")]
    NotFound(u32),
    #[error("camera {0} is a virtual camera; using it could loop our own output back in")]
    Feedback(u32),
    #[error("bad {format} frame: {reason}")]
    Decode { format: FrameFormat, reason: String },
    #[error(transparent)]
    BadFrame(#[from] BadFrame),
    #[error("camera thread stopped unexpectedly")]
    ThreadDied,
    #[error("the camera driver is not responding")]
    Stalled,
    #[error("the camera driver is stuck; unplug the camera or restart PhantomCam")]
    TooManyStuck,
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
        if is_virtual(&info) {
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
        let raw = self.camera.frame()?;
        let captured_at = capture_time(raw.capture_timestamp());
        let (width, height) = (self.format.width(), self.format.height());
        let rgba = decode(self.format.format(), raw.buffer(), width, height)?;
        self.next_id += 1;
        Ok(Frame::new(self.next_id, captured_at, width, height, rgba)?)
    }
}

impl Drop for CameraSource {
    fn drop(&mut self) {
        let _ = self.camera.stop_stream();
    }
}

/// Converts the driver's wall-clock capture time to the monotonic clock shared with audio.
/// Falls back to now if there is no timestamp or it is implausible.
fn capture_time(timestamp: Option<Duration>) -> Instant {
    let now = Instant::now();
    let wall = SystemTime::now().duration_since(UNIX_EPOCH).ok();
    let age = wall.zip(timestamp).and_then(|(wall, t)| wall.checked_sub(t));
    age.filter(|age| *age < Duration::from_secs(1))
        .and_then(|age| now.checked_sub(age))
        .unwrap_or(now)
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
        // Drivers may pad rows, which shows up as an exact number of longer rows.
        FrameFormat::YUYV if raw.len().is_multiple_of(height as usize) => {
            color::yuyv_to_rgba(raw, width, height, raw.len() / height as usize)
                .ok_or_else(|| bad(format!("{} bytes for {width}x{height}", raw.len())))
        }
        FrameFormat::YUYV => Err(bad(format!("{} bytes for {width}x{height}", raw.len()))),
        _ => Err(bad("unsupported format".into())),
    }
}

/// Generated still gradient with a bar moving across it, paced at `fps`. For tests and offline benchmarks only.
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
        // The bar covers a thirtieth of the width, so most of the picture stays put.
        let bar = self.next_id as u32 * 4 % w.max(1);
        let pixel = move |x, y| {
            if (bar..bar + w / 30).contains(&x) {
                [255; 4]
            } else {
                [(x * 255 / w) as u8, (y * 255 / h) as u8, 128, 255]
            }
        };
        let rgba = (0..h).flat_map(|y| (0..w).flat_map(move |x| pixel(x, y))).collect();
        Ok(Frame::new(self.next_id, Instant::now(), w, h, rgba)?)
    }
}

/// Runs a source on its own thread, keeping only the newest frame.
/// Dropping it stops the thread and releases the device. A thread stuck inside a
/// driver call is abandoned after a short wait, so stopping never hangs; the
/// device is then released when the call returns or the process exits.
/// Only a few such threads are allowed at once.
pub struct CaptureThread {
    pub frames: Arc<Mailbox<Frame>>,
    pub description: String,
    pub size: (u32, u32),
    thread: Option<Handle>,
    stuck: &'static Stuck,
}

type Handle = JoinHandle<Result<(), CaptureError>>;

/// Capture threads that did not stop when asked.
struct Stuck(Mutex<Vec<Handle>>);

static STUCK: Stuck = Stuck(Mutex::new(Vec::new()));
const MAX_STUCK: usize = 3;

impl Stuck {
    fn count(&self) -> usize {
        let mut threads = self.0.lock().unwrap_or_else(|e| e.into_inner());
        threads.retain(|t| !t.is_finished());
        threads.len()
    }

    fn join(&self, thread: Handle) -> Result<(), CaptureError> {
        match join_within(thread, STOP_TIMEOUT) {
            Ok(result) => result.unwrap_or(Err(CaptureError::ThreadDied)),
            Err(thread) => {
                self.0.lock().unwrap_or_else(|e| e.into_inner()).push(thread);
                Err(CaptureError::Stalled)
            }
        }
    }
}

/// How many capture threads are stuck in a driver, each possibly holding a camera open.
pub fn stuck_threads() -> usize {
    STUCK.count()
}

impl CaptureThread {
    /// `open` runs on the capture thread, which owns the device throughout.
    pub fn start<S: CaptureSource>(
        open: impl FnOnce() -> Result<S, CaptureError> + Send + 'static,
    ) -> Result<Self, CaptureError> {
        Self::start_in(&STUCK, open)
    }

    fn start_in<S: CaptureSource>(
        stuck: &'static Stuck,
        open: impl FnOnce() -> Result<S, CaptureError> + Send + 'static,
    ) -> Result<Self, CaptureError> {
        if stuck.count() >= MAX_STUCK {
            return Err(CaptureError::TooManyStuck);
        }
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
                        Err(CaptureError::Decode { .. } | CaptureError::BadFrame(_)) if bad_in_a_row < 10 => {
                            bad_in_a_row += 1
                        }
                        Err(e) => return Err(e),
                    }
                }
                Ok(())
            })();
            out.close();
            result
        });
        match rx.recv_timeout(OPEN_TIMEOUT) {
            Ok((description, size)) => Ok(Self {
                frames,
                description,
                size,
                thread: Some(thread),
                stuck,
            }),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                frames.close();
                stuck.0.lock().unwrap_or_else(|e| e.into_inner()).push(thread);
                Err(CaptureError::Stalled)
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err(stuck.join(thread).err().unwrap_or(CaptureError::ThreadDied))
            }
        }
    }

    /// Stops capture and returns the error that ended it, if any.
    pub fn stop(mut self) -> Result<(), CaptureError> {
        self.frames.close();
        self.thread.take().map_or(Ok(()), |thread| self.stuck.join(thread))
    }
}

const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_TIMEOUT: Duration = Duration::from_secs(1);

impl Drop for CaptureThread {
    fn drop(&mut self) {
        self.frames.close();
        if let Some(thread) = self.thread.take() {
            let _ = self.stuck.join(thread);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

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
    fn stuck_cameras_do_not_hang_and_cannot_pile_up() {
        static STUCK: Stuck = Stuck(Mutex::new(Vec::new()));
        struct Blocked(Arc<AtomicBool>, Arc<AtomicBool>);
        impl CaptureSource for Blocked {
            fn describe(&self) -> String {
                "blocked".into()
            }
            fn size(&self) -> (u32, u32) {
                (2, 2)
            }
            fn next_frame(&mut self) -> Result<Frame, CaptureError> {
                self.1.store(true, Ordering::SeqCst);
                while !self.0.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(CaptureError::ThreadDied)
            }
        }
        let release = Arc::new(AtomicBool::new(false));
        let start = || {
            let (release, reading) = (release.clone(), Arc::new(AtomicBool::new(false)));
            let entered = reading.clone();
            let capture = CaptureThread::start_in(&STUCK, || Ok(Blocked(release, entered)))?;
            // A thread stopped before its first read would simply exit.
            while !reading.load(Ordering::SeqCst) {
                std::thread::yield_now();
            }
            Ok::<_, CaptureError>(capture)
        };
        let began = Instant::now();
        assert!(matches!(start().unwrap().stop(), Err(CaptureError::Stalled)));
        for n in 2..=MAX_STUCK {
            drop(start().unwrap());
            assert_eq!(STUCK.count(), n);
        }
        assert!(matches!(start(), Err(CaptureError::TooManyStuck)));
        assert!(began.elapsed() < Duration::from_secs(6));

        // Once the driver lets go, the threads are gone and the camera works again.
        release.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(STUCK.count(), 0);
        assert!(start().is_ok());
    }

    #[test]
    fn virtual_cameras_are_recognised_by_driver_not_just_name() {
        let camera = |name, driver| CameraInfo::new(name, driver, "", CameraIndex::Index(0));
        assert!(is_virtual(&camera("Integrated Webcam", "v4l2 loopback")));
        assert!(is_virtual(&camera("PhantomCam", "")));
        assert!(!is_virtual(&camera("Integrated Webcam", "uvcvideo")));
    }

    #[test]
    fn capture_time_uses_the_driver_clock_when_plausible() {
        let wall = || SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let age = capture_time(Some(wall() - Duration::from_millis(40)))
            .elapsed()
            .as_millis();
        assert!((40..60).contains(&age), "{age}");
        for bad in [None, Some(Duration::ZERO), Some(wall() + Duration::from_secs(9))] {
            assert!(capture_time(bad).elapsed() < Duration::from_millis(20));
        }
    }

    #[test]
    fn padded_yuyv_rows_decode_and_uneven_ones_do_not() {
        // 2x2 pixels in 6-byte rows: 4 bytes of video, 2 of padding.
        assert_eq!(decode(FrameFormat::YUYV, &[128; 12], 2, 2).unwrap().len(), 16);
        assert!(decode(FrameFormat::YUYV, &[128; 11], 2, 2).is_err());
    }

    #[test]
    fn open_failure_reaches_the_caller() {
        let r = CaptureThread::start(|| Err::<SyntheticSource, _>(CaptureError::NotFound(9)));
        assert!(matches!(r, Err(CaptureError::NotFound(9))));
    }
}
