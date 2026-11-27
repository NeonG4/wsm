//! The microphone, and telling talking from quiet.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

/// Whisper's sample rate.
pub const RATE_16K: u32 = 16_000;

/// How long it waits for you to start talking.
const START_WITHIN: Duration = Duration::from_secs(8);
/// How long a pause ends what you're saying.
const PAUSE_ENDS: Duration = Duration::from_millis(850);
/// Whisper hears 30 seconds at a time; a turn ends a little before.
const LONGEST: Duration = Duration::from_secs(28);
/// Sound kept from just before you started, so the first word isn't clipped.
const PREROLL: Duration = Duration::from_millis(400);
/// One step of the talking detector.
const FRAME: Duration = Duration::from_millis(30);
/// Steps above the noise in a row that count as talking.
const START_FRAMES: usize = 4;

/// The default microphone, open while this lives. Mono samples at its own rate pile up until taken.
pub struct Mic {
    _stream: cpal::Stream,
    rate: u32,
    samples: Arc<Mutex<Vec<f32>>>,
}

impl Mic {
    pub fn open() -> anyhow::Result<Self> {
        let host = cpal::default_host();
        let device = host.default_input_device().ok_or_else(|| anyhow!("no microphone found"))?;
        let config = device.default_input_config().context("reading the microphone's format")?;
        let (rate, channels, format) = (config.sample_rate(), config.channels() as usize, config.sample_format());
        let samples = Arc::new(Mutex::new(Vec::<f32>::with_capacity(rate as usize * 4)));
        let sink = samples.clone();
        let on_error = |e| eprintln!("microphone: {e}");
        macro_rules! stream {
            ($t:ty, $to_f32:expr) => {
                device.build_input_stream::<$t, _, _>(
                    config.config(),
                    move |data: &[$t], _| {
                        let mut out = sink.lock().unwrap_or_else(|e| e.into_inner());
                        for frame in data.chunks(channels.max(1)) {
                            let sum: f32 = frame.iter().map(|&s| $to_f32(s)).sum();
                            out.push(sum / frame.len() as f32);
                        }
                    },
                    on_error,
                    None,
                )
            };
        }
        let stream = match format {
            cpal::SampleFormat::F32 => stream!(f32, |s: f32| s),
            cpal::SampleFormat::I16 => stream!(i16, |s: i16| s as f32 / 32768.0),
            cpal::SampleFormat::I32 => stream!(i32, |s: i32| s as f32 / 2_147_483_648.0),
            cpal::SampleFormat::U16 => stream!(u16, |s: u16| (s as f32 - 32768.0) / 32768.0),
            other => return Err(anyhow!("the microphone's sample format ({other:?}) isn't supported")),
        }
        .context("opening the microphone")?;
        stream.play().context("starting the microphone")?;
        Ok(Mic { _stream: stream, rate, samples })
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// What arrived since last time.
    pub fn take(&self) -> Vec<f32> {
        std::mem::take(&mut *self.samples.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

pub enum TurnEnd {
    /// Nobody said anything.
    Silence,
    /// You talked, then paused.
    Spoke,
}

/// One turn of talking, from the microphone's samples: when you started, when you paused.
/// Talking is sound well above the room's own noise, which it keeps learning while it's quiet.
pub struct Turn {
    rate: u32,
    frame_len: usize,
    /// Everything heard this turn, at the microphone's rate.
    all: Vec<f32>,
    /// How much of `all` the detector has looked at.
    seen: usize,
    noise: Option<f32>,
    loud_run: usize,
    /// Where talking started in `all`, and how many samples since the last loud step.
    started: Option<usize>,
    quiet: usize,
}

impl Turn {
    pub fn new(rate: u32) -> Self {
        let frame_len = (rate as f64 * FRAME.as_secs_f64()) as usize;
        Turn { rate, frame_len, all: Vec::new(), seen: 0, noise: None, loud_run: 0, started: None, quiet: 0 }
    }

    fn samples(&self, d: Duration) -> usize {
        (self.rate as f64 * d.as_secs_f64()) as usize
    }

    pub fn push(&mut self, samples: &[f32]) {
        self.all.extend_from_slice(samples);
        while self.seen + self.frame_len <= self.all.len() {
            let frame = &self.all[self.seen..self.seen + self.frame_len];
            let rms = (frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32).sqrt();
            let noise = *self.noise.get_or_insert(rms);
            let threshold = (noise * 3.5).max(0.004);
            let loud = rms > threshold;
            if loud {
                self.loud_run += 1;
                self.quiet = 0;
                if self.started.is_none() && self.loud_run >= START_FRAMES {
                    let back = self.samples(PREROLL) + self.frame_len * START_FRAMES;
                    self.started = Some(self.seen.saturating_sub(back));
                }
            } else {
                self.loud_run = 0;
                self.quiet += self.frame_len;
                // The room's noise, learned while nobody talks (quickly downwards, slowly upwards).
                let rate = if rms < noise { 0.2 } else { 0.03 };
                self.noise = Some(noise + (rms - noise) * rate);
            }
            self.seen += self.frame_len;
        }
    }

    pub fn speaking(&self) -> bool {
        self.started.is_some()
    }

    pub fn end(&self) -> Option<TurnEnd> {
        match self.started {
            None if self.all.len() >= self.samples(START_WITHIN) => Some(TurnEnd::Silence),
            None => None,
            Some(start) if self.quiet >= self.samples(PAUSE_ENDS) || self.all.len() - start >= self.samples(LONGEST) => {
                Some(TurnEnd::Spoke)
            }
            Some(_) => None,
        }
    }

    /// What you've said this turn, at 16 kHz.
    pub fn speech_16k(&self) -> Vec<f32> {
        let from = self.started.unwrap_or(0);
        resample(&self.all[from..], self.rate, RATE_16K)
    }
}

/// To another sample rate: each output sample is the average of the input around it (which
/// also keeps out what the lower rate can't hold).
pub fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || input.is_empty() {
        return input.to_vec();
    }
    let ratio = from as f64 / to as f64;
    // Up: straight lines between the samples.
    if to > from {
        let out_len = (input.len() as f64 / ratio) as usize;
        return (0..out_len)
            .map(|i| {
                let t = i as f64 * ratio;
                let k = t.floor() as usize;
                let (a, b) = (input[k.min(input.len() - 1)], input[(k + 1).min(input.len() - 1)]);
                a + (b - a) * (t - k as f64) as f32
            })
            .collect();
    }
    let out_len = (input.len() as f64 / ratio) as usize;
    let mut prefix = Vec::with_capacity(input.len() + 1);
    prefix.push(0f64);
    for &s in input {
        prefix.push(prefix.last().unwrap() + s as f64);
    }
    let half = (ratio / 2.0).max(0.5);
    (0..out_len)
        .map(|i| {
            let center = (i as f64 + 0.5) * ratio;
            let lo = ((center - half).floor().max(0.0) as usize).min(input.len() - 1);
            let hi = ((center + half).ceil() as usize).clamp(lo + 1, input.len());
            ((prefix[hi] - prefix[lo]) / (hi - lo) as f64) as f32
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, secs: f64, amp: f32) -> Vec<f32> {
        (0..(rate as f64 * secs) as usize).map(|i| amp * (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin()).collect()
    }

    fn noise(rate: u32, secs: f64, amp: f32) -> Vec<f32> {
        let mut x = 12345u32;
        (0..(rate as f64 * secs) as usize)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                amp * (x as f32 / u32::MAX as f32 * 2.0 - 1.0)
            })
            .collect()
    }

    #[test]
    fn resampling_keeps_the_length_and_level() {
        let out = resample(&vec![0.5; 48_000], 48_000, 16_000);
        assert_eq!(out.len(), 16_000);
        assert!(out.iter().all(|&s| (s - 0.5).abs() < 1e-6));
        let up = resample(&[0.0, 1.0, 0.0], 24_000, 48_000);
        assert_eq!(up, [0.0, 0.5, 1.0, 0.5, 0.0, 0.0]);
    }

    #[test]
    fn a_turn_ends_on_a_pause_and_keeps_the_start() {
        let rate = 48_000;
        let mut t = Turn::new(rate);
        t.push(&noise(rate, 1.0, 0.002));
        assert!(t.end().is_none() && !t.speaking());
        t.push(&tone(rate, 1.5, 0.2));
        assert!(t.speaking());
        assert!(t.end().is_none(), "still talking");
        t.push(&noise(rate, 0.5, 0.002));
        assert!(t.end().is_none(), "a short breath isn't the end");
        t.push(&noise(rate, 0.5, 0.002));
        assert!(matches!(t.end(), Some(TurnEnd::Spoke)));
        // The tone plus the pause plus a little from before it started.
        let secs = t.speech_16k().len() as f64 / 16_000.0;
        assert!((2.4..3.0).contains(&secs), "{secs}");
    }

    #[test]
    fn nothing_said_is_silence() {
        let rate = 16_000;
        let mut t = Turn::new(rate);
        t.push(&noise(rate, 8.1, 0.003));
        assert!(matches!(t.end(), Some(TurnEnd::Silence)));
    }
}
