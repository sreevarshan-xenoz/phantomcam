use rustfft::{Fft, FftPlanner, num_complex::Complex};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub struct AudioTransient {
    /// When the sound began (to within 10 ms), on the same clock as video frames.
    pub onset: Instant,
    pub peak: f32,
    pub duration_ms: f32,
    /// Share of spectral energy above 1.5 kHz; snaps are bright, thumps are not.
    pub high_ratio: f32,
    pub clipped: bool,
}

struct Event {
    onset: Instant,
    start_hop: u64,
    peak: f32,
    high_ratio: f32,
    clipped: bool,
}

/// Finds short, bright, sudden sounds: 20 ms windows every 10 ms, compared
/// with an adaptive noise floor. Thresholds are starting points for Phase 2 tuning.
pub struct TransientDetector {
    hop: usize,
    window: Vec<f32>,
    pending: Vec<f32>,
    hops: u64,
    noise_floor: f32,
    /// When the next block should start, if nothing was lost.
    expected: Option<Instant>,
    /// Previous input and output of the DC filter.
    dc: (f32, f32),
    event: Option<Event>,
    fft: Arc<dyn Fft<f32>>,
    high_bin: usize,
}

/// Timestamps of consecutive blocks can be this far off before it counts as a gap.
const MAX_JITTER: Duration = Duration::from_millis(20);
const WARMUP_HOPS: u64 = 20;
const ONSET_RATIO: f32 = 6.0;
const MIN_PEAK: f32 = 0.02;
const MAX_HOPS: u64 = 10;
const MIN_HIGH_RATIO: f32 = 0.4;

impl TransientDetector {
    pub fn new(sample_rate: u32) -> Self {
        let hop = sample_rate as usize / 100;
        Self {
            hop,
            window: vec![0.0; hop * 2],
            pending: Vec::new(),
            hops: 0,
            noise_floor: 0.0,
            expected: None,
            dc: (0.0, 0.0),
            event: None,
            fft: FftPlanner::new().plan_fft_forward(hop * 2),
            // Bins are 50 Hz apart because the window is 20 ms.
            high_bin: 1500 / 50,
        }
    }

    /// `captured_at` is the time of the first sample.
    pub fn push(&mut self, samples: &[f32], captured_at: Instant) -> Vec<AudioTransient> {
        let length = |samples: usize| Duration::from_secs_f64(samples as f64 / (self.hop * 100) as f64);
        let continues = self.expected.is_some_and(|expected| {
            let (early, late) = (expected.min(captured_at), expected.max(captured_at));
            late.duration_since(early) < MAX_JITTER
        });
        self.expected = Some(captured_at + length(samples.len()));
        if !continues {
            // Audio was lost. Joining the pieces would invent a click and shift later timestamps.
            self.pending.clear();
            self.window.fill(0.0);
            self.event = None;
            self.dc = (samples.first().copied().unwrap_or(0.0), 0.0);
        }
        // The first hop can begin with samples left over from the previous block.
        let leftover = length(self.pending.len());
        let start = captured_at.checked_sub(leftover).unwrap_or(captured_at);
        self.pending.extend_from_slice(samples);
        let mut found = Vec::new();
        let pending = std::mem::take(&mut self.pending);
        let mut hops = pending.chunks_exact(self.hop);
        for (i, hop) in (&mut hops).enumerate() {
            found.extend(self.process(hop, start + Duration::from_millis(10) * i as u32));
        }
        self.pending = hops.remainder().to_vec();
        found
    }

    fn process(&mut self, hop: &[f32], time: Instant) -> Option<AudioTransient> {
        self.window.copy_within(self.hop.., 0);
        // One-pole high-pass near 80 Hz: microphones can carry a large, drifting DC offset.
        for (out, &x) in self.window[self.hop..].iter_mut().zip(hop) {
            self.dc = (x, x - self.dc.0 + 0.99 * self.dc.1);
            *out = self.dc.1;
        }
        let clipped = hop.iter().any(|s| s.abs() >= 0.999);
        let hop = &self.window[self.hop..];
        let index = self.hops;
        self.hops += 1;
        let rms = (hop.iter().map(|s| s * s).sum::<f32>() / hop.len() as f32).sqrt();
        let peak = hop.iter().fold(0.0f32, |m, s| m.max(s.abs()));

        if index < WARMUP_HOPS {
            self.noise_floor = self.noise_floor.max(rms);
            return None;
        }
        let threshold = self.noise_floor.max(1e-4) * ONSET_RATIO;
        let loud = rms > threshold;
        match &mut self.event {
            None if loud && peak > MIN_PEAK => {
                let high_ratio = self.high_ratio();
                self.event = Some(Event {
                    onset: time,
                    start_hop: index,
                    peak,
                    high_ratio,
                    clipped,
                });
                None
            }
            None => {
                // Rises slowly, falls quickly, so one click does not raise the floor.
                let rate = if rms > self.noise_floor { 0.02 } else { 0.2 };
                self.noise_floor += (rms - self.noise_floor) * rate;
                None
            }
            Some(event) if loud => {
                event.peak = event.peak.max(peak);
                event.clipped |= clipped;
                if index - event.start_hop > MAX_HOPS {
                    // Sustained sound: adapt so steady noise stops counting as loud.
                    self.noise_floor += (rms - self.noise_floor) * 0.02;
                }
                None
            }
            Some(_) => {
                let event = self.event.take()?;
                let hops = index - event.start_hop;
                (hops <= MAX_HOPS && event.high_ratio >= MIN_HIGH_RATIO).then_some(AudioTransient {
                    onset: event.onset,
                    peak: event.peak,
                    duration_ms: hops as f32 * 10.0,
                    high_ratio: event.high_ratio,
                    clipped: event.clipped,
                })
            }
        }
    }

    fn high_ratio(&self) -> f32 {
        let n = self.window.len() as f32;
        let mut spectrum: Vec<_> = self
            .window
            .iter()
            .enumerate()
            .map(|(i, s)| Complex::new(s * (std::f32::consts::PI * i as f32 / n).sin().powi(2), 0.0))
            .collect();
        self.fft.process(&mut spectrum);
        let energy = |bins: &[Complex<f32>]| bins.iter().map(|c| c.norm_sqr()).sum::<f32>();
        // Skip DC and mains hum.
        let half = &spectrum[2..self.window.len() / 2];
        energy(&half[self.high_bin - 2..]) / energy(half).max(f32::MIN_POSITIVE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: usize = 48_000;

    fn noise(len: usize, level: f32, mut seed: u32) -> Vec<f32> {
        (0..len)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed as f32 / u32::MAX as f32 * 2.0 - 1.0) * level
            })
            .collect()
    }

    fn add(track: &mut [f32], at_ms: usize, sound: impl Iterator<Item = f32>) {
        for (t, s) in track[at_ms * RATE / 1000..].iter_mut().zip(sound) {
            *t += s;
        }
    }

    fn click(level: f32) -> impl Iterator<Item = f32> {
        noise(RATE / 50, level, 7)
            .into_iter()
            .enumerate()
            .map(|(i, s)| s * (-(i as f32) / 200.0).exp())
    }

    fn tone(hz: f32, ms: usize, level: f32) -> impl Iterator<Item = f32> {
        (0..ms * RATE / 1000).map(move |i| (i as f32 / RATE as f32 * hz * std::f32::consts::TAU).sin() * level)
    }

    /// Feeds uneven blocks, as a real callback would. Returns onsets in milliseconds.
    fn detect(track: &[f32]) -> Vec<(f32, AudioTransient)> {
        let mut d = TransientDetector::new(RATE as u32);
        let start = Instant::now();
        let at = |samples: usize| start + Duration::from_secs_f64(samples as f64 / RATE as f64);
        let found = track.chunks(333).enumerate().flat_map(|(i, c)| d.push(c, at(i * 333)));
        found.map(|t| ((t.onset - start).as_secs_f32() * 1000.0, t)).collect()
    }

    #[test]
    fn finds_each_click_at_the_right_time() {
        let mut track = noise(RATE * 3, 0.002, 1);
        add(&mut track, 1000, click(0.6));
        add(&mut track, 2005, click(0.6));
        let found = detect(&track);
        assert_eq!(found.len(), 2, "{found:?}");
        for ((at, t), ms) in found.iter().zip([1000.0, 2005.0]) {
            assert!((at - ms).abs() <= 10.0, "{t:?}");
            assert!(t.high_ratio > 0.4 && t.duration_ms <= 50.0 && !t.clipped);
        }
    }

    #[test]
    fn ignores_silence_steady_noise_thumps_and_long_sounds() {
        assert!(detect(&vec![0.0; RATE]).is_empty());
        assert!(detect(&noise(RATE * 2, 0.2, 3)).is_empty());
        let mut thump = noise(RATE * 2, 0.002, 1);
        add(&mut thump, 1000, tone(90.0, 50, 0.6));
        assert!(detect(&thump).is_empty());
        let mut whistle = noise(RATE * 3, 0.002, 1);
        add(&mut whistle, 1000, tone(3000.0, 800, 0.5));
        assert!(detect(&whistle).is_empty());
    }

    /// Seen on a real laptop: the input starts at -1.0 and takes over a second to settle.
    #[test]
    fn hears_a_click_while_the_dc_offset_settles() {
        let mut track = noise(RATE * 3, 0.002, 1);
        add(&mut track, 700, click(0.4));
        for (i, s) in track.iter_mut().enumerate() {
            let t = i as f32 / RATE as f32;
            *s = (*s - (-(t - 0.4).max(0.0) / 0.16).exp()).clamp(-1.0, 1.0);
        }
        let found = detect(&track);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!((found[0].0 - 700.0).abs() <= 10.0);
    }

    #[test]
    fn a_gap_neither_sounds_like_a_click_nor_shifts_later_times() {
        let mut track = noise(RATE * 3, 0.002, 1);
        // The level differs across the gap, which would be a loud step if joined.
        track[RATE * 3 / 2..].iter_mut().for_each(|s| *s += 0.5);
        add(&mut track, 2000, click(0.4));
        let mut d = TransientDetector::new(RATE as u32);
        let start = Instant::now();
        let mut found = Vec::new();
        for (i, block) in track.chunks(333).enumerate() {
            let ms = (i * 333) as f64 / 48.0;
            if !(1400.0..1700.0).contains(&ms) {
                found.extend(d.push(block, start + Duration::from_secs_f64(ms / 1000.0)));
            }
        }
        assert_eq!(found.len(), 1, "{found:?}");
        let at = (found[0].onset - start).as_secs_f32() * 1000.0;
        assert!((at - 2000.0).abs() <= 10.0, "{at}");
    }

    #[test]
    fn flags_clipping() {
        let mut track = noise(RATE * 2, 0.002, 1);
        add(&mut track, 1000, click(3.0));
        track.iter_mut().for_each(|s| *s = s.clamp(-1.0, 1.0));
        assert!(detect(&track)[0].1.clipped);
    }
}
