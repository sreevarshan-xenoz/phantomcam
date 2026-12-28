//! Microphone capture and transient (snap-like click) detection.
//! Audio is analysed in memory and never stored or sent anywhere.

mod transient;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ringbuf::HeapRb;
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
pub use transient::{AudioTransient, TransientDetector};

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("no microphone found")]
    NoDevice,
    #[error("microphone: {0}")]
    Device(#[from] cpal::Error),
    #[error("the microphone stopped")]
    Stopped,
    #[error("unsupported sample format {0}")]
    Format(cpal::SampleFormat),
}

pub fn devices() -> Result<Vec<String>, AudioError> {
    let host = cpal::default_host();
    Ok(host
        .input_devices()?
        .filter_map(|d| Some(d.description().ok()?.name().to_owned()))
        .collect())
}

/// Samples delivered by one callback, and when the first was captured.
struct Block {
    len: usize,
    captured_at: Instant,
}

/// A live microphone stream. Dropping it releases the device.
pub struct Microphone {
    pub name: String,
    pub sample_rate: u32,
    samples: ringbuf::HeapCons<f32>,
    blocks: ringbuf::HeapCons<Block>,
    dropped: Arc<AtomicU64>,
    errors: Arc<AtomicU64>,
    _stream: cpal::Stream,
}

impl Microphone {
    pub fn open_default() -> Result<Self, AudioError> {
        let device = cpal::default_host()
            .default_input_device()
            .ok_or(AudioError::NoDevice)?;
        let config = device.default_input_config()?;
        let sample_rate = config.sample_rate();
        // Half a second of slack before the callback has to drop samples.
        let (producer, samples) = HeapRb::<f32>::new(sample_rate as usize / 2).split();
        let (block_producer, blocks) = HeapRb::<Block>::new(1024).split();
        let (dropped, errors) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let format = config.sample_format();
        let sink = Sink {
            producer,
            blocks: block_producer,
            channels: config.channels() as usize,
            dropped: dropped.clone(),
        };
        let stream = match format {
            cpal::SampleFormat::F32 => build::<f32>(&device, config.into(), sink, errors.clone()),
            cpal::SampleFormat::I16 => build::<i16>(&device, config.into(), sink, errors.clone()),
            cpal::SampleFormat::I32 => build::<i32>(&device, config.into(), sink, errors.clone()),
            other => return Err(AudioError::Format(other)),
        }?;
        stream.play()?;
        let name = device.description().map(|d| d.name().to_owned()).unwrap_or_default();
        Ok(Self {
            name,
            sample_rate,
            samples,
            blocks,
            dropped,
            errors,
            _stream: stream,
        })
    }

    /// Replaces `out` with the next captured block and returns when its first
    /// sample was captured, on the same clock as video frames.
    pub fn read(&mut self, out: &mut Vec<f32>) -> Option<Instant> {
        out.clear();
        let block = self.blocks.try_pop()?;
        out.extend(self.samples.pop_iter().take(block.len));
        Some(block.captured_at)
    }

    pub fn dropped_samples(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub fn stream_errors(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }
}

/// The default microphone with a detector for sharp sounds.
pub struct Ears {
    microphone: Microphone,
    detector: TransientDetector,
    buffer: Vec<f32>,
    heard: Instant,
}

/// Longest wait for audio before the microphone counts as gone.
const SILENCE_LIMIT: Duration = Duration::from_secs(2);

impl Ears {
    pub fn open_default() -> Result<Self, AudioError> {
        let microphone = Microphone::open_default()?;
        Ok(Self {
            detector: TransientDetector::new(microphone.sample_rate),
            microphone,
            buffer: Vec::new(),
            heard: Instant::now(),
        })
    }

    /// Sharp sounds since the last call.
    pub fn listen(&mut self) -> Result<Vec<AudioTransient>, AudioError> {
        let mut found = Vec::new();
        while let Some(captured_at) = self.microphone.read(&mut self.buffer) {
            found.extend(self.detector.push(&self.buffer, captured_at));
            self.heard = Instant::now();
        }
        if self.heard.elapsed() > SILENCE_LIMIT {
            return Err(AudioError::Stopped);
        }
        Ok(found)
    }
}

struct Sink {
    producer: ringbuf::HeapProd<f32>,
    blocks: ringbuf::HeapProd<Block>,
    channels: usize,
    dropped: Arc<AtomicU64>,
}

impl Sink {
    /// Keeps or drops the block as a whole, so the samples kept always match their timestamps.
    fn push<T: cpal::SizedSample>(&mut self, data: &[T], captured_at: Instant)
    where
        f32: cpal::FromSample<T>,
    {
        let len = data.len() / self.channels;
        if self.producer.vacant_len() < len || self.blocks.is_full() {
            self.dropped.fetch_add(len as u64, Ordering::Relaxed);
            return;
        }
        // Samples first: a block is only visible to the reader once they are all there.
        for frame in data.chunks_exact(self.channels) {
            let sum: f32 = frame
                .iter()
                .map(|&s| <f32 as cpal::FromSample<T>>::from_sample_(s))
                .sum();
            let _ = self.producer.try_push(sum / self.channels as f32);
        }
        let _ = self.blocks.try_push(Block { len, captured_at });
    }
}

fn build<T: cpal::SizedSample>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    mut sink: Sink,
    errors: Arc<AtomicU64>,
) -> Result<cpal::Stream, cpal::Error>
where
    f32: cpal::FromSample<T>,
{
    device.build_input_stream(
        config,
        // Real-time callback: no locks, allocation or logging in here.
        move |data: &[T], info: &cpal::InputCallbackInfo| {
            let now = Instant::now();
            let stamp = info.timestamp();
            let age = stamp.callback.checked_duration_since(stamp.capture).unwrap_or_default();
            sink.push(data, now.checked_sub(age).unwrap_or(now));
        },
        move |_| {
            errors.fetch_add(1, Ordering::Relaxed);
        },
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overflow_drops_whole_blocks_and_keeps_timestamps_aligned() {
        let (producer, mut samples) = HeapRb::<f32>::new(5).split();
        let (blocks, mut read) = HeapRb::<Block>::new(4).split();
        let dropped = Arc::new(AtomicU64::new(0));
        let mut sink = Sink {
            producer,
            blocks,
            channels: 2,
            dropped: dropped.clone(),
        };
        let t0 = Instant::now();
        let at = |ms| t0 + std::time::Duration::from_millis(ms);
        sink.push(&[0.0f32, 1.0, 1.0, 1.0, 0.0, 0.0], at(0));
        sink.push(&[0.9f32; 6], at(10));
        sink.push(&[0.25f32; 4], at(20));
        assert_eq!(dropped.load(Ordering::Relaxed), 3);
        let mut next = || {
            let b = read.try_pop().unwrap();
            (b.captured_at, samples.pop_iter().take(b.len).collect::<Vec<_>>())
        };
        assert_eq!(next(), (at(0), vec![0.5, 1.0, 0.0]));
        assert_eq!(next(), (at(20), vec![0.25, 0.25]));
    }
}
