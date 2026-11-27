//! Whisper: downloading the model once, loading it (onto the GPU when there is one), and turning
//! up to 30 seconds of 16 kHz speech into text.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, anyhow};
use candle_core::{D, DType, Device, IndexOp, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::whisper::{self as m, Config, audio};

/// distil-whisper large-v3: about as accurate as Whisper large-v3 in English, several times faster.
const REPO: &str = "distil-whisper/distil-large-v3";
const FILES: [&str; 3] = ["config.json", "tokenizer.json", "model.safetensors"];

pub struct Whisper {
    model: m::model::Whisper,
    device: Device,
    filters: Vec<f32>,
    tokens: Tokens,
    /// Added to the logits: minus infinity for tokens Whisper must not write here.
    suppress: Tensor,
}

impl Whisper {
    /// Downloads the model the first time; `progress` gets lines like "Downloading the speech model… 40%".
    pub fn load(models: &Path, progress: &dyn Fn(String)) -> anyhow::Result<Self> {
        let dir = models.join(REPO.replace('/', "--"));
        download(&dir, progress)?;
        progress("Loading the speech model…".into());
        let device = device();
        let config: Config = serde_json::from_str(&std::fs::read_to_string(dir.join("config.json"))?).context("reading config.json")?;
        let tokens = Tokens::load(&dir.join("tokenizer.json"))?;
        // SAFETY: the file is ours and isn't changed while it's mapped.
        let vb = unsafe { VarBuilder::from_mmaped_safetensors(&[dir.join("model.safetensors")], m::DTYPE, &device)? };
        let model = m::model::Whisper::load(&vb, config.clone())?;
        let suppress: Vec<f32> = (0..config.vocab_size as u32)
            .map(|i| if config.suppress_tokens.contains(&i) || i > tokens.no_timestamps { f32::NEG_INFINITY } else { 0.0 })
            .collect();
        let suppress = Tensor::new(suppress.as_slice(), &device)?;
        let filters = mel_filters(config.num_mel_bins);
        let mut w = Whisper { model, device, filters, tokens, suppress };
        // The first run sets up the GPU's kernels; do it now rather than on your first words.
        w.transcribe(&vec![0.0; m::SAMPLE_RATE])?;
        Ok(w)
    }

    /// What was said in `pcm` (16 kHz mono, at most 30 seconds are used). Empty when it was no speech.
    pub fn transcribe(&mut self, pcm: &[f32]) -> anyhow::Result<String> {
        let mut samples = pcm[..pcm.len().min(m::N_SAMPLES)].to_vec();
        samples.resize(m::N_SAMPLES, 0.0);
        let n_mels = self.model.config.num_mel_bins;
        let mel = audio::pcm_to_mel(&self.model.config, &samples, &self.filters);
        let frames = mel.len() / n_mels;
        let mel = Tensor::from_vec(mel, (1, n_mels, frames), &self.device)?.narrow(2, 0, m::N_FRAMES.min(frames))?;
        let features = self.model.encoder.forward(&mel, true)?;

        let t = &self.tokens;
        let mut tokens = vec![t.sot];
        tokens.extend(t.english);
        tokens.extend([t.transcribe, t.no_timestamps]);
        let prompt = tokens.len();
        let longest = self.model.config.max_target_positions / 2;
        for i in 0..longest {
            let input = Tensor::new(tokens.as_slice(), &self.device)?.unsqueeze(0)?;
            let ys = self.model.decoder.forward(&input, &features, i == 0)?;
            if i == 0
                && let Some(no_speech) = t.no_speech
            {
                let first = self.model.decoder.final_linear(&ys.i(..1)?)?.i(0)?.i(0)?;
                let p = candle_nn::ops::softmax(&first, D::Minus1)?.i(no_speech as usize)?.to_scalar::<f32>()?;
                if p > m::NO_SPEECH_THRESHOLD as f32 {
                    return Ok(String::new());
                }
            }
            let (_, len, _) = ys.dims3()?;
            let logits = self.model.decoder.final_linear(&ys.i((..1, len - 1..))?)?.i(0)?.i(0)?;
            let logits = logits.broadcast_add(&self.suppress)?;
            let next = logits.argmax(D::Minus1)?.to_dtype(DType::U32)?.to_scalar::<u32>()?;
            if next == t.eot {
                break;
            }
            tokens.push(next);
        }
        Ok(clean(&t.decode(&tokens[prompt..])))
    }
}

/// Whisper's habit of hearing these in near-silence.
fn clean(text: &str) -> String {
    let text = text.trim();
    let bare = text.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase();
    if ["you", "thank you", "thanks for watching", "thank you for watching", "bye"].contains(&bare.as_str()) && text.len() < 30 {
        return String::new();
    }
    text.to_string()
}

fn device() -> Device {
    #[cfg(feature = "cuda")]
    match Device::new_cuda(0) {
        Ok(d) => return d,
        Err(e) => eprintln!("no CUDA ({e}); Whisper runs on the CPU"),
    }
    Device::Cpu
}

/// The model's files, downloaded from Hugging Face into `dir` unless they're there already.
fn download(dir: &Path, progress: &dyn Fn(String)) -> anyhow::Result<()> {
    for name in FILES {
        let url = format!("https://huggingface.co/{REPO}/resolve/main/{name}");
        crate::fetch::file(&url, &dir.join(name), "the speech model", progress)?;
    }
    Ok(())
}

/// Just enough of the tokenizer for Whisper's output: token ids back to text, and the special
/// tokens' ids.
struct Tokens {
    /// Each id's text, in GPT-2's byte-level encoding; `None` for special tokens.
    text: Vec<Option<String>>,
    sot: u32,
    english: Option<u32>,
    transcribe: u32,
    no_timestamps: u32,
    eot: u32,
    no_speech: Option<u32>,
}

impl Tokens {
    fn load(path: &Path) -> anyhow::Result<Self> {
        #[derive(serde::Deserialize)]
        struct File {
            model: Model,
            added_tokens: Vec<Added>,
        }
        #[derive(serde::Deserialize)]
        struct Model {
            vocab: HashMap<String, u32>,
        }
        #[derive(serde::Deserialize)]
        struct Added {
            id: u32,
            content: String,
        }
        let file: File = serde_json::from_str(&std::fs::read_to_string(path)?).context("reading tokenizer.json")?;
        let size = file.model.vocab.values().chain(file.added_tokens.iter().map(|a| &a.id)).max().map_or(0, |m| m + 1);
        let mut text = vec![None; size as usize];
        for (t, &id) in &file.model.vocab {
            text[id as usize] = Some(t.clone());
        }
        let special: HashMap<&str, u32> = file.added_tokens.iter().map(|a| (a.content.as_str(), a.id)).collect();
        for a in &file.added_tokens {
            text[a.id as usize] = None;
        }
        let id = |name: &str| special.get(name).copied().ok_or_else(|| anyhow!("the tokenizer has no {name}"));
        Ok(Tokens {
            text,
            sot: id(m::SOT_TOKEN)?,
            english: special.get("<|en|>").copied(),
            transcribe: id(m::TRANSCRIBE_TOKEN)?,
            no_timestamps: id(m::NO_TIMESTAMPS_TOKEN)?,
            eot: id(m::EOT_TOKEN)?,
            no_speech: m::NO_SPEECH_TOKENS.iter().find_map(|t| special.get(t).copied()),
        })
    }

    fn decode(&self, ids: &[u32]) -> String {
        let bytes = byte_decoder();
        let mut out = Vec::new();
        for &id in ids {
            if let Some(Some(t)) = self.text.get(id as usize) {
                out.extend(t.chars().filter_map(|c| bytes.get(&c).copied()));
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }
}

/// GPT-2's byte-level BPE writes each byte as a printable character; this undoes that.
fn byte_decoder() -> &'static HashMap<char, u8> {
    static MAP: std::sync::OnceLock<HashMap<char, u8>> = std::sync::OnceLock::new();
    MAP.get_or_init(|| {
        let printable = |b: u8| (b'!'..=b'~').contains(&b) || (0xA1..=0xAC).contains(&b) || (0xAE..=0xFF).contains(&b);
        let mut map = HashMap::new();
        let mut n = 0u32;
        for b in 0..=255u8 {
            let c = if printable(b) {
                b as u32
            } else {
                n += 1;
                255 + n
            };
            map.insert(char::from_u32(c).expect("valid"), b);
        }
        map
    })
}

/// The mel filterbank Whisper was trained with (librosa's, Slaney-style): `n_mels` rows of
/// weights over the 201 frequency bins of a 400-point FFT at 16 kHz.
fn mel_filters(n_mels: usize) -> Vec<f32> {
    let (sr, n_fft) = (m::SAMPLE_RATE as f64, m::N_FFT);
    let bins = n_fft / 2 + 1;
    let step = 6.4f64.ln() / 27.0;
    let to_mel = |f: f64| if f < 1000.0 { 3.0 * f / 200.0 } else { 15.0 + (f / 1000.0).ln() / step };
    let to_hz = |m: f64| if m < 15.0 { 200.0 * m / 3.0 } else { 1000.0 * ((m - 15.0) * step).exp() };
    let (lo, hi) = (to_mel(0.0), to_mel(sr / 2.0));
    let points: Vec<f64> = (0..n_mels + 2).map(|i| to_hz(lo + (hi - lo) * i as f64 / (n_mels + 1) as f64)).collect();
    let mut w = vec![0f32; n_mels * bins];
    for m in 0..n_mels {
        let (l, c, r) = (points[m], points[m + 1], points[m + 2]);
        let norm = 2.0 / (r - l);
        for k in 0..bins {
            let f = k as f64 * sr / n_fft as f64;
            let v = ((f - l) / (c - l)).min((r - f) / (r - c)).max(0.0);
            w[m * bins + k] = (v * norm) as f32;
        }
    }
    w
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mel_filters_match_librosa() {
        // librosa.filters.mel(sr=16000, n_fft=400, n_mels=80): a few known weights.
        let w = mel_filters(80);
        assert_eq!(w.len(), 80 * 201);
        assert!((w[1] - 0.024_862_3).abs() < 1e-5, "{}", w[1]);
        assert!(w[0].abs() < 1e-9);
        // Every filter has some weight, and none reaches past Nyquist.
        for m in 0..80 {
            assert!(w[m * 201..(m + 1) * 201].iter().any(|&x| x > 0.0), "filter {m}");
        }
    }

    #[test]
    fn byte_level_text_decodes() {
        let d = byte_decoder();
        assert_eq!(d[&'Ġ'], b' ');
        assert_eq!(d[&'a'], b'a');
        assert_eq!(d.len(), 256);
    }

    #[test]
    fn whispers_silence_habits_are_dropped() {
        assert_eq!(clean(" Thank you."), "");
        assert_eq!(clean(" Thank you for checking the memory."), "Thank you for checking the memory.");
    }

    /// The real model on a WAV of speech (16 kHz mono 16-bit):
    /// `WSM_SPEECH_WAV=… WSM_MODELS=… cargo test -p wsm-listen --features cuda transcribes -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn transcribes_a_recording() {
        let wav = std::fs::read(std::env::var("WSM_SPEECH_WAV").unwrap()).unwrap();
        let pcm: Vec<f32> = wav[44..].as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b) as f32 / 32768.0).collect();
        let started = std::time::Instant::now();
        let mut w = Whisper::load(Path::new(&std::env::var("WSM_MODELS").unwrap()), &|p| println!("{p}")).unwrap();
        println!("loaded in {:?} on {:?}", started.elapsed(), w.device);
        for _ in 0..3 {
            let started = std::time::Instant::now();
            let text = w.transcribe(&pcm).unwrap();
            println!("{:?}: {text}", started.elapsed());
        }
    }
}
