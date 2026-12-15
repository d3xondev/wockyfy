//! Sound visualisation: a tap on the playing source copies samples into a
//! ring buffer; each frame we FFT the newest window into log-spaced bands.

use rodio::Source;
use rustfft::{num_complex::Complex, FftPlanner};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const N: usize = 2048;
pub const BANDS: usize = 56;

pub struct Ring {
    pub buf: Vec<f32>,
    pub pos: usize,
    pub rate: u32,
}

pub type Shared = Arc<Mutex<Ring>>;

pub fn shared() -> Shared {
    Arc::new(Mutex::new(Ring { buf: vec![0.0; N], pos: 0, rate: 44100 }))
}

/// Passes audio through untouched, keeping a mono copy for the visualiser.
pub struct Tap<S> {
    inner: S,
    ring: Shared,
    acc: f32,
    n: u16,
    batch: Vec<f32>,
}

impl<S: Source> Tap<S> {
    pub fn new(inner: S, ring: Shared) -> Tap<S> {
        Tap { inner, ring, acc: 0.0, n: 0, batch: Vec::with_capacity(512) }
    }
}

impl<S: Source> Iterator for Tap<S> {
    type Item = rodio::Sample;
    fn next(&mut self) -> Option<rodio::Sample> {
        let s = self.inner.next()?;
        self.acc += s;
        self.n += 1;
        let ch = self.inner.channels().max(1);
        if self.n >= ch {
            self.batch.push(self.acc / ch as f32);
            self.acc = 0.0;
            self.n = 0;
            if self.batch.len() >= 512 {
                if let Ok(mut r) = self.ring.lock() {
                    r.rate = self.inner.sample_rate();
                    for v in self.batch.drain(..) {
                        let p = r.pos;
                        r.buf[p] = v;
                        r.pos = (p + 1) % N;
                    }
                } else {
                    self.batch.clear();
                }
            }
        }
        Some(s)
    }
}

impl<S: Source> Source for Tap<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }
    fn channels(&self) -> rodio::ChannelCount {
        self.inner.channels()
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        self.inner.sample_rate()
    }
    fn total_duration(&self) -> Option<Duration> {
        self.inner.total_duration()
    }
    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        self.inner.try_seek(pos)
    }
}

pub struct Analyzer {
    fft: Arc<dyn rustfft::Fft<f32>>,
    window: Vec<f32>,
    /// smoothed 0..1 per band
    pub bands: [f32; BANDS],
    /// smoothed 0..1 low-end energy
    pub bass: f32,
}

impl Analyzer {
    pub fn new() -> Analyzer {
        let fft = FftPlanner::new().plan_fft_forward(N);
        let window = (0..N).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / N as f32).cos()).collect();
        Analyzer { fft, window, bands: [0.0; BANDS], bass: 0.0 }
    }

    /// `live` = audio is playing; otherwise everything falls to rest.
    pub fn update(&mut self, ring: &Shared, live: bool, dt: f32) {
        let mut target = [0.0f32; BANDS];
        let mut bass_t = 0.0;
        if live {
            let (samples, rate) = {
                let r = ring.lock().unwrap();
                let mut v = Vec::with_capacity(N);
                v.extend_from_slice(&r.buf[r.pos..]);
                v.extend_from_slice(&r.buf[..r.pos]);
                (v, r.rate as f32)
            };
            let mut data: Vec<Complex<f32>> = samples.iter().zip(&self.window).map(|(s, w)| Complex::new(s * w, 0.0)).collect();
            self.fft.process(&mut data);
            let mag: Vec<f32> = data[..N / 2].iter().map(|c| c.norm() / (N as f32 * 0.25)).collect();
            let bin_hz = rate / N as f32;
            let (lo, hi) = (35.0f32, 15000.0f32);
            for (b, t) in target.iter_mut().enumerate() {
                let f0 = lo * (hi / lo).powf(b as f32 / BANDS as f32);
                let f1 = lo * (hi / lo).powf((b + 1) as f32 / BANDS as f32);
                let (k0, k1) = ((f0 / bin_hz) as usize, ((f1 / bin_hz) as usize).max((f0 / bin_hz) as usize + 1));
                let m = mag[k0.min(N / 2 - 1)..k1.min(N / 2)].iter().cloned().fold(0.0, f32::max);
                // tilt so highs aren't always tiny, then dB -> 0..1
                let db = 20.0 * (m * (1.0 + b as f32 / BANDS as f32 * 3.0) + 1e-9).log10();
                *t = ((db + 58.0) / 50.0).clamp(0.0, 1.0);
            }
            let k_hi = ((140.0 / bin_hz) as usize).max(2);
            let bass_m = mag[1..k_hi].iter().cloned().fold(0.0, f32::max);
            bass_t = (((20.0 * (bass_m + 1e-9).log10()) + 30.0) / 26.0).clamp(0.0, 1.0);
        }
        for (v, t) in self.bands.iter_mut().zip(target) {
            *v = if t > *v { *v + (t - *v) * 0.55 } else { (*v - dt * 1.6).max(t) };
        }
        self.bass = if bass_t > self.bass { self.bass + (bass_t - self.bass) * 0.5 } else { (self.bass - dt * 2.2).max(bass_t) };
    }

    pub fn active(&self) -> bool {
        self.bass > 0.001 || self.bands.iter().any(|v| *v > 0.001)
    }
}
