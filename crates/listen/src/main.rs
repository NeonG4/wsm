//! `wsm-listen`: the Talk window's ears and voice, run by the agent. It listens to the default
//! microphone, notices when you start and stop talking, and transcribes what you said with
//! Whisper (distil-whisper large-v3), on the GPU when it's built with `--features cuda`; and it
//! speaks Claude's replies with Kokoro (`speak.rs`).
//!
//! Talks to the agent like `wsm listen-helper` does (see `wsm_protocol::listen`): `listen`,
//! `stop`, `speak {…}` and `hush` lines in, JSON lines out. The models are downloaded once into
//! the folder given with `--models`, loaded when the helper starts, and kept warm until the helper
//! has been idle for a while, when it quits to give the memory back (the agent starts it again
//! when needed).

#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod fetch;
#[cfg(windows)]
mod phonemes;
#[cfg(windows)]
mod speak;
#[cfg(windows)]
mod whisper;

#[cfg(not(windows))]
fn main() {
    eprintln!("wsm-listen runs on Windows only");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    run::main();
}

#[cfg(windows)]
mod run {
    use std::io::{BufRead, Write};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::mpsc::{Receiver, channel};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use wsm_protocol::listen::{Heard, Speak, Voice};

    use crate::audio::{Mic, Turn, TurnEnd};
    use crate::speak::{DEFAULT_VOICE, Speaker, level};
    use crate::whisper::Whisper;

    /// Quit after this long without a `listen`, to give the GPU's memory back.
    const IDLE_QUIT: Duration = Duration::from_secs(15 * 60);
    /// While you talk, what you've said so far is transcribed this often (if that's quick).
    const PARTIAL_EVERY: Duration = Duration::from_millis(900);

    static GENERATION: AtomicU64 = AtomicU64::new(0);
    static BUSY: AtomicBool = AtomicBool::new(false);

    fn line(v: &impl serde::Serialize) {
        if let Ok(line) = serde_json::to_string(v) {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{line}").and_then(|()| out.flush());
        }
    }

    fn say(heard: &Heard) {
        line(heard);
        if matches!(heard, Heard::Failed { .. }) {
            // The agent starts a fresh helper next time.
            std::process::exit(0);
        }
    }

    fn voice(v: &Voice) {
        line(v);
    }

    fn current(generation: u64) -> bool {
        GENERATION.load(Ordering::Acquire) == generation
    }

    pub fn main() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut args = std::env::args().skip(1);
        let (mut models, mut prepare) = (None, false);
        while let Some(a) = args.next() {
            match a.as_str() {
                "--models" => models = args.next().map(PathBuf::from),
                "--prepare" => prepare = true,
                _ => {}
            }
        }
        let Some(models) = models else {
            eprintln!("usage: wsm-listen --models <folder> [--prepare]");
            std::process::exit(2);
        };
        // Just download and check the models, then quit.
        if prepare {
            let ready = Whisper::load(&models, &|text| eprintln!("{text}"))
                .and_then(|_| crate::speak::prepare(&models, &|text| eprintln!("{text}")));
            match ready {
                Ok(()) => eprintln!("The speech models are ready."),
                Err(e) => {
                    eprintln!("{e:#}");
                    std::process::exit(1);
                }
            }
            return;
        }

        let (tx, rx) = channel::<u64>();
        let (speak_tx, speak_rx) = channel::<crate::speak::Speak>();
        let last_listen = Arc::new(Mutex::new(Instant::now()));
        let speaker = Speaker::start(models.clone(), speak_rx, voice);
        std::thread::spawn(move || worker(rx, models));
        {
            let last_listen = last_listen.clone();
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_secs(30));
                    let idle = last_listen.lock().unwrap_or_else(|e| e.into_inner()).elapsed();
                    if idle >= IDLE_QUIT && !BUSY.load(Ordering::Acquire) {
                        std::process::exit(0);
                    }
                }
            });
        }
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            match line.trim() {
                "listen" => {
                    *last_listen.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
                    let generation = GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
                    let _ = tx.send(generation);
                }
                "stop" => {
                    GENERATION.fetch_add(1, Ordering::AcqRel);
                }
                "hush" => speaker.hush(),
                other => {
                    if let Some(json) = other.strip_prefix("speak ")
                        && let Ok(s) = serde_json::from_str::<Speak>(json)
                    {
                        *last_listen.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
                        let voice = s.voice.filter(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
                        let _ = speak_tx.send(crate::speak::Speak {
                            id: s.id,
                            text: s.text,
                            voice: voice.unwrap_or_else(|| DEFAULT_VOICE.into()),
                        });
                    }
                }
            }
        }
        // The agent went away.
        std::process::exit(0);
    }

    fn worker(rx: Receiver<u64>, models: PathBuf) {
        // Get the model ready straight away: the first `listen` is usually on its way.
        let mut whisper = match Whisper::load(&models, &|text| say(&Heard::Preparing { text })) {
            Ok(w) => w,
            Err(e) => return say(&Heard::failed(format!("Couldn't load the speech model: {e:#}"), None)),
        };
        while let Ok(generation) = rx.recv() {
            if !current(generation) {
                continue;
            }
            BUSY.store(true, Ordering::Release);
            match listen_once(&mut whisper, generation) {
                Ok(Some(heard)) if current(generation) => say(&heard),
                Ok(_) => {}
                Err(e) if current(generation) => say(&Heard::failed(format!("Speech recognition failed: {e:#}"), None)),
                Err(_) => {}
            }
            BUSY.store(false, Ordering::Release);
        }
    }

    /// One turn: wait for you to talk, then hear you out until you pause.
    fn listen_once(whisper: &mut Whisper, generation: u64) -> anyhow::Result<Option<Heard>> {
        let mic = match Mic::open() {
            Ok(m) => m,
            Err(e) => {
                return Ok(Some(Heard::failed(
                    format!("Couldn't open the microphone: {e:#}. Check one is plugged in and desktop apps may use it."),
                    Some("ms-settings:privacy-microphone"),
                )));
            }
        };
        say(&Heard::Listening);
        let mut turn = Turn::new(mic.rate());
        let mut last_partial = Instant::now();
        let mut partial_cost = Duration::ZERO;
        let mut shown = -1f32;
        loop {
            if !current(generation) {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(30));
            let samples = mic.take();
            // How loud you are, for the animation.
            if !samples.is_empty() {
                let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
                let lvl = (level(rms) * 100.0).round() / 100.0;
                if (lvl - shown).abs() >= 0.02 {
                    shown = lvl;
                    say(&Heard::Level { level: lvl });
                }
            }
            turn.push(&samples);
            match turn.end() {
                Some(TurnEnd::Silence) => return Ok(Some(Heard::Silence)),
                Some(TurnEnd::Spoke) => break,
                None => {}
            }
            // Show what you've said so far, if transcribing keeps up.
            if turn.speaking() && last_partial.elapsed() >= PARTIAL_EVERY.max(partial_cost * 2) {
                let started = Instant::now();
                let text = whisper.transcribe(&turn.speech_16k())?;
                partial_cost = started.elapsed();
                last_partial = Instant::now();
                if !text.is_empty() && current(generation) {
                    say(&Heard::Hearing { text });
                }
            }
        }
        drop(mic);
        let text = whisper.transcribe(&turn.speech_16k())?;
        Ok(Some(if text.is_empty() { Heard::Silence } else { Heard::Said { text } }))
    }
}
