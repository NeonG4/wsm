//! Claude's voice: Kokoro (82M, a small neural text-to-speech model) run with ONNX Runtime on the
//! CPU, played on the default speakers. Replies are spoken a sentence at a time, so the first
//! words start while the rest is still being made, and how loud it is right now is reported for
//! the Talk window's animation.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ort::session::Session;
use ort::value::Tensor;
use wsm_protocol::listen::Voice as Said;

use crate::phonemes::{DICTIONARIES, Phonemizer, sentences};

const REPO: &str = "onnx-community/Kokoro-82M-v1.0-ONNX";
/// Kokoro's sample rate.
const RATE: u32 = 24_000;
pub const DEFAULT_VOICE: &str = "af_heart";
/// Kokoro reads at most this many phonemes at once.
const MAX_TOKENS: usize = 510;
/// A breath between sentences.
const BETWEEN: Duration = Duration::from_millis(90);
/// The speakers are let go after this long with nothing to say.
const RELEASE_AFTER: Duration = Duration::from_secs(8);

/// What the helper is asked to say.
pub struct Speak {
    pub id: u64,
    pub text: String,
    pub voice: String,
}

/// The reply being spoken (0 for none); a hush sets it to 0.
pub static CURRENT: AtomicU64 = AtomicU64::new(0);

struct Kokoro {
    _env: ort::environment::Environment,
    session: Session,
    vocab: HashMap<char, i64>,
    phonemizer: Phonemizer,
    dir: PathBuf,
    styles: HashMap<String, Vec<f32>>,
}

impl Kokoro {
    fn load(models: &Path, progress: &dyn Fn(String)) -> anyhow::Result<Self> {
        let dir = models.join("kokoro");
        let base = format!("https://huggingface.co/{REPO}/resolve/main");
        crate::fetch::file(&format!("{base}/onnx/model.onnx"), &dir.join("model.onnx"), "Claude's voice", progress)?;
        crate::fetch::file(&format!("{base}/tokenizer.json"), &dir.join("tokenizer.json"), "Claude's voice", progress)?;
        for (name, url) in DICTIONARIES {
            crate::fetch::file(url, &dir.join(name), "Claude's dictionary", progress)?;
        }
        let env = ort::init().with_name("wsm-voice").build().map_err(|e| anyhow!("ONNX Runtime: {e}"))?;
        let threads = std::thread::available_parallelism().map_or(4, |n| (n.get() / 2).clamp(2, 8));
        let session = Session::builder(&env)
            .map_err(|e| anyhow!("{e}"))?
            .with_intra_threads(threads)
            .map_err(|e| anyhow!("{e}"))?
            .commit_from_file(dir.join("model.onnx"))
            .map_err(|e| anyhow!("loading Kokoro: {e}"))?;
        #[derive(serde::Deserialize)]
        struct Tokenizer {
            model: Model,
        }
        #[derive(serde::Deserialize)]
        struct Model {
            vocab: HashMap<String, i64>,
        }
        let t: Tokenizer = serde_json::from_str(&std::fs::read_to_string(dir.join("tokenizer.json"))?).context("reading Kokoro's tokenizer")?;
        let vocab = t.model.vocab.into_iter().filter_map(|(k, v)| (k.chars().count() == 1).then(|| (k.chars().next().expect("one"), v))).collect();
        let phonemizer = Phonemizer::load(&dir)?;
        Ok(Kokoro { _env: env, session, vocab, phonemizer, dir, styles: HashMap::new() })
    }

    /// A voice's style table (rows of 256), downloaded the first time it's used.
    fn style(&mut self, voice: &str) -> anyhow::Result<&[f32]> {
        if !self.styles.contains_key(voice) {
            let path = self.dir.join("voices").join(format!("{voice}.bin"));
            crate::fetch::file(&format!("https://huggingface.co/{REPO}/resolve/main/voices/{voice}.bin"), &path, "a voice", &|_| {})?;
            let bytes = std::fs::read(&path)?;
            let floats: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect();
            if floats.len() < 256 {
                anyhow::bail!("{voice}.bin is too short");
            }
            self.styles.insert(voice.to_string(), floats);
        }
        Ok(&self.styles[voice])
    }

    /// `text` spoken by `voice`, at 24 kHz.
    fn say(&mut self, text: &str, voice: &str) -> anyhow::Result<Vec<f32>> {
        let phonemes = self.phonemizer.phonemes(text);
        let mut ids: Vec<i64> = phonemes.chars().filter_map(|c| self.vocab.get(&c).copied()).collect();
        ids.truncate(MAX_TOKENS);
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let n = ids.len();
        let voice = if self.style(voice).is_ok() { voice } else { DEFAULT_VOICE };
        let table = self.style(voice)?;
        let row = n.min(table.len() / 256 - 1);
        let style = table[row * 256..(row + 1) * 256].to_vec();
        let mut input = Vec::with_capacity(n + 2);
        input.push(0);
        input.extend(ids);
        input.push(0);
        let len = input.len();
        let outputs = self.session.run(ort::inputs![
            "input_ids" => Tensor::from_array(([1usize, len], input))?,
            "style" => Tensor::from_array(([1usize, 256], style))?,
            "speed" => Tensor::from_array(([1usize], vec![1.0f32]))?,
        ])?;
        let (_, audio) = outputs[0].try_extract_tensor::<f32>()?;
        Ok(audio.to_vec())
    }
}

/// Download and check the voice (with the default voice's style), then let it go.
pub fn prepare(models: &Path, progress: &dyn Fn(String)) -> anyhow::Result<()> {
    let mut k = Kokoro::load(models, progress)?;
    k.say("Ready.", DEFAULT_VOICE)?;
    Ok(())
}

/// What's playing: samples at the speakers' rate, and how loud it is.
#[derive(Default)]
struct Playing {
    queue: VecDeque<f32>,
    /// The reply these samples belong to, and whether all of it is queued.
    id: u64,
    complete: bool,
    level: f32,
}

/// The default speakers, open while this lives.
struct Speakers {
    _stream: cpal::Stream,
    rate: u32,
}

impl Speakers {
    fn open(playing: Arc<Mutex<Playing>>) -> anyhow::Result<Self> {
        let device = cpal::default_host().default_output_device().ok_or_else(|| anyhow!("no speakers found"))?;
        let config = device.default_output_config().context("reading the speakers' format")?;
        let (rate, channels, format) = (config.sample_rate(), config.channels() as usize, config.sample_format());
        macro_rules! stream {
            ($t:ty, $from:expr) => {
                device.build_output_stream::<$t, _, _>(
                    config.config(),
                    move |out: &mut [$t], _| {
                        let mut p = playing.lock().unwrap_or_else(|e| e.into_inner());
                        let mut sum = 0f32;
                        let frames = out.len() / channels.max(1);
                        for frame in out.chunks_mut(channels.max(1)) {
                            let s = p.queue.pop_front().unwrap_or(0.0);
                            sum += s * s;
                            frame.fill($from(s));
                        }
                        let rms = (sum / frames.max(1) as f32).sqrt();
                        // Quick to rise, slower to fall, like a VU meter.
                        p.level = if rms > p.level { rms } else { p.level * 0.85 + rms * 0.15 };
                    },
                    |e| eprintln!("speakers: {e}"),
                    None,
                )
            };
        }
        let stream = match format {
            cpal::SampleFormat::F32 => stream!(f32, |s: f32| s),
            cpal::SampleFormat::I16 => stream!(i16, |s: f32| (s.clamp(-1.0, 1.0) * 32767.0) as i16),
            cpal::SampleFormat::I32 => stream!(i32, |s: f32| (s.clamp(-1.0, 1.0) as f64 * 2_147_483_647.0) as i32),
            cpal::SampleFormat::U16 => stream!(u16, |s: f32| ((s.clamp(-1.0, 1.0) + 1.0) * 32767.5) as u16),
            other => return Err(anyhow!("the speakers' sample format ({other:?}) isn't supported")),
        }
        .context("opening the speakers")?;
        stream.play().context("starting the speakers")?;
        Ok(Speakers { _stream: stream, rate })
    }
}

/// Loudness 0–1 for the animation, on a decibel scale (−50 dB is silent, −8 dB is loud).
pub fn level(rms: f32) -> f32 {
    let db = 20.0 * rms.max(1e-6).log10();
    ((db + 50.0) / 42.0).clamp(0.0, 1.0)
}

/// Drop what's left of the reply being spoken.
fn hush(playing: &Mutex<Playing>) {
    CURRENT.store(0, Ordering::Release);
    let mut p = playing.lock().unwrap_or_else(|e| e.into_inner());
    p.queue.clear();
    p.id = 0;
}

pub struct Speaker {
    playing: Arc<Mutex<Playing>>,
}

impl Speaker {
    /// Load Kokoro (downloading it the first time) on a thread of its own, and speak what comes
    /// in on `rx`. `say` reports to the agent.
    pub fn start(models: PathBuf, rx: Receiver<Speak>, say: fn(&Said)) -> Self {
        let playing = Arc::new(Mutex::new(Playing::default()));
        {
            let playing = playing.clone();
            std::thread::spawn(move || run(models, rx, playing, say));
        }
        {
            let playing = playing.clone();
            std::thread::spawn(move || watch(playing, say));
        }
        Speaker { playing }
    }

    pub fn hush(&self) {
        hush(&self.playing);
    }
}

fn run(models: PathBuf, rx: Receiver<Speak>, playing: Arc<Mutex<Playing>>, say: fn(&Said)) {
    let mut kokoro = Kokoro::load(&models, &|text| say(&Said::VoicePreparing { text }));
    if let Err(e) = &kokoro {
        eprintln!("Claude's voice isn't available: {e:#}");
    }
    let mut speakers: Option<Speakers> = None;
    let mut idle_since = Instant::now();
    loop {
        let job = match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(job) => job,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                // Let the speakers go once there's nothing left to play.
                let empty = playing.lock().unwrap_or_else(|e| e.into_inner()).queue.is_empty();
                if !empty {
                    idle_since = Instant::now();
                } else if speakers.is_some() && idle_since.elapsed() > RELEASE_AFTER {
                    speakers = None;
                }
                continue;
            }
            Err(_) => return,
        };
        idle_since = Instant::now();
        let k = match &mut kokoro {
            Ok(k) => k,
            Err(e) => {
                say(&Said::VoiceFailed { id: job.id, message: format!("{e:#}") });
                continue;
            }
        };
        if speakers.is_none() {
            match Speakers::open(playing.clone()) {
                Ok(s) => speakers = Some(s),
                Err(e) => {
                    say(&Said::VoiceFailed { id: job.id, message: format!("{e:#}") });
                    continue;
                }
            }
        }
        let rate = speakers.as_ref().expect("just opened").rate;
        CURRENT.store(job.id, Ordering::Release);
        {
            let mut p = playing.lock().unwrap_or_else(|e| e.into_inner());
            p.queue.clear();
            p.id = job.id;
            p.complete = false;
        }
        let mut started = false;
        for sentence in sentences(&job.text, 220) {
            if CURRENT.load(Ordering::Acquire) != job.id {
                break;
            }
            let audio = match k.say(&sentence, &job.voice) {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("couldn't say “{sentence}”: {e:#}");
                    if !started {
                        say(&Said::VoiceFailed { id: job.id, message: format!("{e:#}") });
                        CURRENT.store(0, Ordering::Release);
                    }
                    break;
                }
            };
            let mut audio = crate::audio::resample(&audio, RATE, rate);
            audio.extend(std::iter::repeat_n(0.0, (rate as f64 * BETWEEN.as_secs_f64()) as usize));
            let mut p = playing.lock().unwrap_or_else(|e| e.into_inner());
            if p.id != job.id {
                break;
            }
            p.queue.extend(audio);
            drop(p);
            if !started {
                started = true;
                say(&Said::VoiceStart { id: job.id });
            }
        }
        let mut p = playing.lock().unwrap_or_else(|e| e.into_inner());
        if p.id == job.id {
            p.complete = true;
        }
    }
}

/// While something plays: its loudness for the animation, and the moment it's done.
fn watch(playing: Arc<Mutex<Playing>>, say: fn(&Said)) {
    let mut shown = -1f32;
    loop {
        std::thread::sleep(Duration::from_millis(45));
        let (id, done, lvl) = {
            let p = playing.lock().unwrap_or_else(|e| e.into_inner());
            (p.id, p.complete && p.queue.is_empty(), level(p.level))
        };
        if id == 0 || CURRENT.load(Ordering::Acquire) != id {
            continue;
        }
        if done {
            playing.lock().unwrap_or_else(|e| e.into_inner()).id = 0;
            CURRENT.store(0, Ordering::Release);
            say(&Said::VoiceEnd { id });
            shown = -1.0;
            continue;
        }
        if (lvl - shown).abs() >= 0.02 {
            shown = lvl;
            say(&Said::VoiceLevel { level: (lvl * 100.0).round() / 100.0 });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loudness_maps_to_zero_to_one() {
        assert_eq!(level(0.0), 0.0);
        assert!(level(0.1) > 0.5 && level(0.1) < 0.9);
        assert_eq!(level(1.0), 1.0);
    }

    /// Kokoro speaking into a WAV file:
    /// `WSM_MODELS=… WSM_SAY_WAV=out.wav cargo test -p wsm-listen kokoro_speaks -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn kokoro_speaks() {
        let models = PathBuf::from(std::env::var("WSM_MODELS").unwrap());
        let started = Instant::now();
        let mut k = Kokoro::load(&models, &|p| println!("{p}")).unwrap();
        println!("loaded in {:?}", started.elapsed());
        let text = "Thunderbolt is pretty relaxed right now: the CPU's at 12% and memory's at 41%. \
                    Chrome is the biggest user. Want me to close anything before 11:30 tonight?";
        for s in sentences(text, 220) {
            println!("{s}\n  {}", k.phonemizer.phonemes(&s));
        }
        let mut all = Vec::new();
        for s in sentences(text, 220) {
            let started = Instant::now();
            let audio = k.say(&s, DEFAULT_VOICE).unwrap();
            println!("{:?} for {:.1} s of speech", started.elapsed(), audio.len() as f64 / RATE as f64);
            all.extend(audio);
        }
        // Also at 16 kHz, for Whisper to check what it hears.
        if let Ok(path) = std::env::var("WSM_SAY_WAV") {
            let at16 = crate::audio::resample(&all, RATE, 16_000);
            write_wav(&path.replace(".wav", "-16k.wav"), &at16, 16_000);
            write_wav(&path, &all, RATE);
        }
    }

    fn write_wav(path: &str, all: &[f32], rate: u32) {
        {
            let mut wav = Vec::new();
            let data = (all.len() * 2) as u32;
            wav.extend(b"RIFF");
            wav.extend((36 + data).to_le_bytes());
            wav.extend(b"WAVEfmt ");
            wav.extend(16u32.to_le_bytes());
            wav.extend(1u16.to_le_bytes());
            wav.extend(1u16.to_le_bytes());
            wav.extend(rate.to_le_bytes());
            wav.extend((rate * 2).to_le_bytes());
            wav.extend(2u16.to_le_bytes());
            wav.extend(16u16.to_le_bytes());
            wav.extend(b"data");
            wav.extend(data.to_le_bytes());
            for s in all {
                wav.extend(((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
            }
            std::fs::write(path, wav).unwrap();
        }
    }
}
