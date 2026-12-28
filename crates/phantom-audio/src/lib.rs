//! Microphone capture and transient (snap-like click) detection.
//! Audio is analysed in memory and never stored or sent anywhere.

mod transient;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ringbuf::HeapRb;
use ringbuf::traits::{Consumer, Producer, Split};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
pub use transient::{AudioTransient, TransientDetector};

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("no microphone found")]
    NoDevice,
    #[error("microphone: {0}")]
    Device(#[from] cpal::Error),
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

/// A live microphone stream. Dropping it releases the device.
pub struct Microphone {
    pub name: String,
    pub sample_rate: u32,
    samples: ringbuf::HeapCons<f32>,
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
        let (dropped, errors) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let format = config.sample_format();
        let sink = Sink {
            producer,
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
            dropped,
            errors,
            _stream: stream,
        })
    }

    /// Moves everything captured since the last call into `out`.
    pub fn read(&mut self, out: &mut Vec<f32>) {
        out.clear();
        out.extend(self.samples.pop_iter());
    }

    pub fn dropped_samples(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    pub fn stream_errors(&self) -> u64 {
        self.errors.load(Ordering::Relaxed)
    }
}

struct Sink {
    producer: ringbuf::HeapProd<f32>,
    channels: usize,
    dropped: Arc<AtomicU64>,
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
        move |data: &[T], _: &_| {
            for frame in data.chunks_exact(sink.channels) {
                let sum: f32 = frame
                    .iter()
                    .map(|&s| <f32 as cpal::FromSample<T>>::from_sample_(s))
                    .sum();
                if sink.producer.try_push(sum / sink.channels as f32).is_err() {
                    sink.dropped.fetch_add(1, Ordering::Relaxed);
                }
            }
        },
        move |_| {
            errors.fetch_add(1, Ordering::Relaxed);
        },
        None,
    )
}
