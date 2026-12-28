//! Types shared by every PhantomCam subsystem.

pub mod color;
mod mailbox;

pub use mailbox::Mailbox;
use std::time::Instant;

/// One video frame: tightly packed RGBA8, full-range sRGB, top row first.
#[derive(Clone, Debug)]
pub struct Frame {
    pub id: u64,
    /// Monotonic time at which the frame reached this process.
    pub captured_at: Instant,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Frame {
    pub fn new(id: u64, captured_at: Instant, width: u32, height: u32, rgba: Vec<u8>) -> Self {
        assert_eq!(rgba.len(), width as usize * height as usize * 4, "frame size mismatch");
        Self {
            id,
            captured_at,
            width,
            height,
            rgba,
        }
    }
}
