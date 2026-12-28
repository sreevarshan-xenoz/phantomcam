//! Types shared by every PhantomCam subsystem.

pub mod color;
mod mailbox;

pub use mailbox::Mailbox;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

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

/// Person probability per pixel, at model resolution.
#[derive(Clone, Debug)]
pub struct AlphaMask {
    /// The frame this was computed from. It must not be used with any other.
    pub frame_id: u64,
    pub width: u32,
    pub height: u32,
    /// Values in 0..=1, row by row.
    pub values: Vec<f32>,
}

/// While hidden, no visible pixel may differ from the empty-room picture by more
/// than this (0..=1 per channel), whatever the person mask says.
pub const ROOM_TOLERANCE: f32 = 0.1;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid frame: {width}x{height} with {bytes} bytes of RGBA")]
pub struct BadFrame {
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
}

/// Larger than any webcam mode, small enough that size arithmetic cannot overflow.
pub const MAX_SIDE: u32 = 8192;

impl Frame {
    pub fn new(id: u64, captured_at: Instant, width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, BadFrame> {
        let sides = 1..=MAX_SIDE;
        if !sides.contains(&width) || !sides.contains(&height) || rgba.len() != width as usize * height as usize * 4 {
            return Err(BadFrame {
                width,
                height,
                bytes: rgba.len(),
            });
        }
        Ok(Self {
            id,
            captured_at,
            width,
            height,
            rgba,
        })
    }
}

/// Joins a thread that might be stuck in a driver. Gives the handle back after `limit`.
pub fn join_within<T>(thread: JoinHandle<T>, limit: Duration) -> Result<std::thread::Result<T>, JoinHandle<T>> {
    let deadline = Instant::now() + limit;
    while !thread.is_finished() {
        if Instant::now() > deadline {
            return Err(thread);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    Ok(thread.join())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_with_impossible_sizes_are_refused() {
        let frame = |w, h, bytes| Frame::new(0, Instant::now(), w, h, vec![0; bytes]);
        assert!(frame(3, 2, 24).is_ok());
        for (w, h, bytes) in [
            (0, 2, 0),
            (2, 0, 0),
            (2, 2, 15),
            (2, 2, 17),
            (MAX_SIDE + 1, 1, 32772),
            (u32::MAX, u32::MAX, 4),
        ] {
            assert_eq!(
                frame(w, h, bytes).unwrap_err(),
                BadFrame {
                    width: w,
                    height: h,
                    bytes
                }
            );
        }
    }
}
