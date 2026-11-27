//! Speech recognition for the Talk window (Windows): Windows' desktop speech recognizer (SAPI)
//! dictating, one utterance at a time. `listen` hears until you pause, reporting the words live
//! as they're recognized; `stop` cuts it short.
//!
//! Not the newer Windows.Media.SpeechRecognition: it only works for apps installed as packages,
//! and fails with "unknown" for a plain program like ours. SAPI works offline and needs only the
//! microphone allowed for desktop apps.
//!
//! Better still is Whisper: when `wsm-listen.exe` (crates/listen) sits next to `wsm.exe`, it's the
//! helper instead, with the same protocol (`wsm_protocol::listen`), and it also speaks Claude's
//! replies in a natural voice (Kokoro).
//!
//! The recognizer runs in a helper process (`wsm listen-helper`), not in the agent, so a
//! recognizer that gets stuck can't take the agent with it: the helper quits after any failure,
//! and the next `listen` starts a fresh one. Inside the helper, one thread of its own keeps the
//! recognizer warm.

use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};

use std::time::{Duration, Instant};

use windows::Win32::Media::Speech::{
    ISpObjectToken, ISpObjectTokenCategory, ISpRecoContext, ISpRecoGrammar, ISpRecoResult, ISpRecognizer, SPCAT_AUDIOIN,
    SPEI_FALSE_RECOGNITION, SPEI_HYPOTHESIS, SPEI_RECOGNITION, SPEI_RESERVED1, SPEI_RESERVED2, SPET_LPARAM_IS_OBJECT,
    SPET_LPARAM_IS_POINTER, SPET_LPARAM_IS_STRING, SPET_LPARAM_IS_TOKEN, SPEVENT, SPEVENTENUM, SPLO_STATIC, SPRS_ACTIVE,
    SPRS_INACTIVE, SPRST_ACTIVE, SPRST_INACTIVE, SpInprocRecognizer, SpObjectToken, SpObjectTokenCategory,
};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
use windows::core::{IUnknown, Interface, PCWSTR, PWSTR};

/// How long it waits for you to start talking, how long a pause ends what you're saying, and
/// the longest it listens at a time.
const START_WITHIN: Duration = Duration::from_secs(8);
const PAUSE_ENDS: Duration = Duration::from_millis(900);
const LONGEST: Duration = Duration::from_secs(60);

pub use wsm_protocol::listen::Heard;

/// Inside the SAPI helper: where what's heard goes.
pub type Sink = Arc<dyn Fn(Heard) + Send + Sync>;
/// In the agent: where the helper's messages go (`Heard` and `Voice`, as JSON for the window).
pub type Relay = Arc<dyn Fn(serde_json::Value) + Send + Sync>;

// --- In the agent: the helper process ----------------------------------------------------------

struct Helper {
    process: std::process::Child,
    input: std::process::ChildStdin,
}

static HELPER: Mutex<Option<Helper>> = Mutex::new(None);
static RELAY: OnceLock<Relay> = OnceLock::new();

/// Where the helper's messages go (the first call wins).
pub fn set_relay(relay: Relay) {
    let _ = RELAY.get_or_init(|| relay);
}

fn relay(v: serde_json::Value) {
    if let Some(r) = RELAY.get() {
        r(v);
    }
}

/// Whisper and Claude's own voice are installed (`wsm-listen.exe` next to us); without them Talk
/// uses Windows' recognizer and the system voice.
pub fn has_voice() -> bool {
    std::env::current_exe().is_ok_and(|exe| exe.with_file_name("wsm-listen.exe").exists())
}

/// A line to the helper, starting it if it isn't running.
fn send(line: &str) -> bool {
    let mut helper = HELPER.lock().unwrap_or_else(|e| e.into_inner());
    // It quits after a failure, or when it's been idle a while: start a fresh one.
    if let Some(h) = helper.as_mut()
        && !matches!(h.process.try_wait(), Ok(None))
    {
        *helper = None;
    }
    if helper.is_none() {
        match spawn_helper() {
            Ok(h) => *helper = Some(h),
            Err(e) => {
                tracing::warn!("couldn't start the speech helper: {e}");
                return false;
            }
        }
    }
    let h = helper.as_mut().expect("just started");
    if writeln!(h.input, "{line}").and_then(|()| h.input.flush()).is_err() {
        *helper = None;
        return false;
    }
    true
}

/// Start listening for one utterance.
pub fn listen() {
    if !send("listen") {
        relay(serde_json::to_value(Heard::failed("Couldn't start speech recognition. Try again.", None)).unwrap_or_default());
    }
}

/// Stop listening (what was heard so far is dropped).
pub fn stop() {
    if let Some(h) = HELPER.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let _ = writeln!(h.input, "stop").and_then(|()| h.input.flush());
    }
}

/// Say a reply in Claude's voice (needs `has_voice`).
pub fn speak(s: &wsm_protocol::listen::Speak) {
    let ok = serde_json::to_string(s).is_ok_and(|json| send(&format!("speak {json}")));
    if !ok {
        relay(serde_json::json!({"kind": "voice_failed", "id": s.id, "message": "the voice helper isn't running"}));
    }
}

/// Stop talking.
pub fn hush() {
    if let Some(h) = HELPER.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        let _ = writeln!(h.input, "hush").and_then(|()| h.input.flush());
    }
}

fn spawn_helper() -> std::io::Result<Helper> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // Whisper (`wsm-listen`, next to us) when it's installed; Windows' own recognizer otherwise.
    let exe = std::env::current_exe()?;
    let whisper = exe.with_file_name("wsm-listen.exe");
    let mut command = if whisper.exists() {
        let models = crate::config::AgentConfig::data_dir().map_err(std::io::Error::other)?.join("models");
        let mut c = Command::new(whisper);
        c.arg("--models").arg(models);
        c
    } else {
        let mut c = Command::new(exe);
        c.arg("listen-helper");
        c
    };
    let mut process = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()?;
    let (Some(input), Some(output)) = (process.stdin.take(), process.stdout.take()) else {
        let _ = process.kill();
        return Err(std::io::Error::other("no pipes to the speech helper"));
    };
    std::thread::Builder::new().name("wsm-listen-relay".into()).spawn(move || {
        for line in std::io::BufReader::new(output).lines().map_while(Result::ok) {
            match serde_json::from_str::<serde_json::Value>(&line) {
                Ok(v) if v["kind"].is_string() => {
                    if matches!(v["kind"].as_str(), Some("failed" | "voice_failed")) {
                        tracing::warn!("Talk's voice helper: {}", v["message"].as_str().unwrap_or(""));
                    }
                    relay(v);
                }
                _ => tracing::debug!("speech helper: {line}"),
            }
        }
    })?;
    Ok(Helper { process, input })
}

// --- In the helper process ---------------------------------------------------------------------

/// `wsm listen-helper`: "listen" and "stop" lines in, what's heard out as JSON lines. Quits when
/// the agent goes away (its input closes) or after any failure, so the next one starts afresh.
pub fn helper() {
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let sink: Sink = Arc::new(move |heard: Heard| {
        let failed = matches!(heard, Heard::Failed { .. });
        if let Ok(line) = serde_json::to_string(&heard) {
            let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
            let _ = writeln!(out, "{line}").and_then(|()| out.flush());
        }
        if failed {
            std::process::exit(0);
        }
    });
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        match line.trim() {
            "listen" => listen_here(sink.clone()),
            "stop" => stop_here(),
            _ => {}
        }
    }
    stop_here();
}

/// Bumped by every `listen` and `stop`: what an older listen hears afterwards is dropped.
static GENERATION: AtomicU64 = AtomicU64::new(0);
static WORKER: OnceLock<Mutex<Sender<u64>>> = OnceLock::new();

/// Start listening for one utterance, in this process.
fn listen_here(sink: Sink) {
    let generation = GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    let worker = WORKER.get_or_init(|| {
        let (tx, rx) = channel::<u64>();
        let spawned = std::thread::Builder::new().name("wsm-listen".into()).spawn(move || worker(rx, sink.clone()));
        if let Err(e) = spawned {
            tracing::warn!("couldn't start speech recognition: {e}");
        }
        Mutex::new(tx)
    });
    let _ = worker.lock().unwrap_or_else(|e| e.into_inner()).send(generation);
}

/// The listen in progress notices within a tenth of a second.
fn stop_here() {
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

fn current(generation: u64) -> bool {
    GENERATION.load(Ordering::Acquire) == generation
}

fn worker(rx: std::sync::mpsc::Receiver<u64>, sink: Sink) {
    // SAFETY: once, on this thread of ours.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut sapi: Option<Sapi> = None;
    while let Ok(generation) = rx.recv() {
        if !current(generation) {
            continue;
        }
        if sapi.is_none() {
            match Sapi::new() {
                Ok(s) => sapi = Some(s),
                Err(e) => {
                    sink(failed(&e));
                    continue;
                }
            }
        }
        let s = sapi.as_ref().expect("just set up");
        match s.once(generation, &sink) {
            Ok(Some(heard)) if current(generation) => sink(heard),
            Ok(_) => {}
            Err(e) => {
                sapi = None;
                if current(generation) {
                    sink(failed(&e));
                }
            }
        }
    }
}

/// Windows' desktop speech recognizer (SAPI), dictating from the default microphone.
struct Sapi {
    recognizer: ISpRecognizer,
    context: ISpRecoContext,
    grammar: ISpRecoGrammar,
}

/// `SPFEI(e)`: an event's bit for `SetInterest`, plus the two bits SAPI checks for.
fn interest(events: &[SPEVENTENUM]) -> u64 {
    events.iter().fold((1u64 << SPEI_RESERVED1.0) | (1u64 << SPEI_RESERVED2.0), |bits, e| bits | (1u64 << e.0))
}

impl Sapi {
    /// Listening to the default microphone.
    fn new() -> windows::core::Result<Self> {
        // SAFETY: plain COM calls on objects we own; the token id string is freed once used.
        unsafe {
            let category: ISpObjectTokenCategory = CoCreateInstance(&SpObjectTokenCategory, None, CLSCTX_ALL)?;
            category.SetId(SPCAT_AUDIOIN, false)?;
            let id = category.GetDefaultTokenId()?;
            let token: ISpObjectToken = CoCreateInstance(&SpObjectToken, None, CLSCTX_ALL)?;
            let set = token.SetId(PCWSTR::null(), PCWSTR(id.0), false);
            CoTaskMemFree(Some(id.0 as *const _));
            set?;
            Self::with_input(&token.cast()?)
        }
    }

    /// Listening to `input`: a microphone's token, or a stream of sound.
    fn with_input(input: &IUnknown) -> windows::core::Result<Self> {
        // SAFETY: plain COM calls on objects we own.
        unsafe {
            let recognizer: ISpRecognizer = CoCreateInstance(&SpInprocRecognizer, None, CLSCTX_ALL)?;
            recognizer.SetInput(input, true)?;
            let context = recognizer.CreateRecoContext()?;
            context.SetNotifyWin32Event()?;
            let events = interest(&[SPEI_RECOGNITION, SPEI_HYPOTHESIS, SPEI_FALSE_RECOGNITION]);
            context.SetInterest(events, events)?;
            let grammar = context.CreateGrammar(0)?;
            grammar.LoadDictation(PCWSTR::null(), SPLO_STATIC)?;
            // The microphone stays closed until someone listens.
            recognizer.SetRecoState(SPRST_INACTIVE)?;
            Ok(Sapi { recognizer, context, grammar })
        }
    }

    /// Hear one utterance: phrases until a pause. `None` when it was stopped.
    fn once(&self, generation: u64, sink: &Sink) -> windows::core::Result<Option<Heard>> {
        // Whatever came in while nobody listened.
        drop(self.events()?);
        // SAFETY: plain COM calls on objects we own.
        unsafe {
            self.grammar.SetDictationState(SPRS_ACTIVE)?;
            self.recognizer.SetRecoState(SPRST_ACTIVE)?;
        }
        sink(Heard::Listening);
        let out = self.hear(generation, sink);
        // SAFETY: as above.
        unsafe {
            let _ = self.grammar.SetDictationState(SPRS_INACTIVE);
            let _ = self.recognizer.SetRecoState(SPRST_INACTIVE);
        }
        out
    }

    fn hear(&self, generation: u64, sink: &Sink) -> windows::core::Result<Option<Heard>> {
        let started = Instant::now();
        let mut said = String::new();
        // When something was last heard (a phrase, or words on their way to one).
        let mut last: Option<Instant> = None;
        loop {
            if !current(generation) {
                return Ok(None);
            }
            // SAFETY: plain COM call; a timeout is S_FALSE.
            let _ = unsafe { self.context.WaitForNotifyEvent(100) };
            for event in self.events()? {
                last = Some(Instant::now());
                match event {
                    Event::Phrase(text) => {
                        if !text.is_empty() {
                            if !said.is_empty() {
                                said.push(' ');
                            }
                            said.push_str(&text);
                            sink(Heard::Hearing { text: said.clone() });
                        }
                    }
                    Event::Guess(text) => {
                        let so_far = if said.is_empty() { text } else { format!("{said} {text}") };
                        sink(Heard::Hearing { text: so_far });
                    }
                    Event::Noise => {}
                }
            }
            let quiet_for = last.map(|t| t.elapsed());
            match quiet_for {
                // You paused after saying something.
                Some(q) if !said.is_empty() && q >= PAUSE_ENDS => return Ok(Some(Heard::Said { text: said })),
                // Sounds, but no words came of them.
                Some(q) if said.is_empty() && q >= START_WITHIN / 2 => return Ok(Some(Heard::Silence)),
                None if started.elapsed() >= START_WITHIN => return Ok(Some(Heard::Silence)),
                _ if started.elapsed() >= LONGEST => {
                    return Ok(Some(if said.is_empty() { Heard::Silence } else { Heard::Said { text: said } }));
                }
                _ => {}
            }
        }
    }

    /// The events waiting, with what SAPI handed over released.
    fn events(&self) -> windows::core::Result<Vec<Event>> {
        let mut out = Vec::new();
        loop {
            let mut batch = [SPEVENT::default(); 16];
            let mut fetched = 0u32;
            // SAFETY: `batch` holds as many events as we ask for.
            unsafe { self.context.GetEvents(batch.len() as u32, batch.as_mut_ptr(), &mut fetched)? };
            for e in &batch[..fetched as usize] {
                let (id, kind) = (e._bitfield & 0xffff, (e._bitfield >> 16) & 0xffff);
                let raw = e.lParam.0 as *mut core::ffi::c_void;
                if raw.is_null() {
                    continue;
                }
                if kind == SPET_LPARAM_IS_OBJECT.0 || kind == SPET_LPARAM_IS_TOKEN.0 {
                    // SAFETY: SAPI gives us a reference to the object, released when this drops.
                    let object = unsafe { IUnknown::from_raw(raw) };
                    let phrase = object.cast::<ISpRecoResult>().ok();
                    let text = || phrase.as_ref().and_then(text_of).unwrap_or_default();
                    match id {
                        x if x == SPEI_RECOGNITION.0 => out.push(Event::Phrase(text())),
                        x if x == SPEI_HYPOTHESIS.0 => out.push(Event::Guess(text())),
                        x if x == SPEI_FALSE_RECOGNITION.0 => out.push(Event::Noise),
                        _ => {}
                    }
                } else if kind == SPET_LPARAM_IS_POINTER.0 || kind == SPET_LPARAM_IS_STRING.0 {
                    // SAFETY: SAPI allocated it with CoTaskMemAlloc for us.
                    unsafe { CoTaskMemFree(Some(raw)) };
                }
            }
            if (fetched as usize) < batch.len() {
                return Ok(out);
            }
        }
    }
}

enum Event {
    /// A finished phrase.
    Phrase(String),
    /// Words on their way to a phrase.
    Guess(String),
    /// Sound that wasn't words.
    Noise,
}

fn text_of(result: &ISpRecoResult) -> Option<String> {
    let mut text = PWSTR::null();
    // SAFETY: SAPI allocates the text; we free it after copying.
    unsafe {
        result.GetText(u32::MAX, u32::MAX, true, &mut text, None).ok()?;
        if text.is_null() {
            return None;
        }
        let out = text.to_string().ok();
        CoTaskMemFree(Some(text.0 as *const _));
        out.map(|t| t.trim().to_string())
    }
}

fn failed(e: &windows::core::Error) -> Heard {
    tracing::warn!("speech recognition failed: {e}");
    match e.code().0 as u32 {
        // E_ACCESSDENIED
        0x8007_0005 => Heard::failed(
            "Windows won't let Workstation Manager use the microphone. Allow desktop apps to use it.",
            Some("ms-settings:privacy-microphone"),
        ),
        // SPERR_NOT_FOUND, SPERR_AUDIO_*: no recognizer, or no microphone
        0x8004_5001 => Heard::failed(
            "Windows has no speech recognizer for your language. Add a speech language in Windows settings.",
            Some("ms-settings:speech"),
        ),
        0x8004_5007..=0x8004_5009 | 0x8004_5032 => Heard::failed(
            "No microphone is available. Plug one in, or allow desktop apps to use it.",
            Some("ms-settings:privacy-microphone"),
        ),
        _ => Heard::failed(format!("Speech recognition failed: {}", e.message()), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dictation from a WAV file of speech: `WSM_SPEECH_WAV=path cargo test -p wsm-agent
    /// hears_a_recording -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn hears_a_recording() {
        use windows::Win32::Media::Speech::{ISpStream, SPFM_OPEN_READONLY, SpStream};
        let path = std::env::var("WSM_SPEECH_WAV").expect("WSM_SPEECH_WAV");
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let stream: ISpStream = CoCreateInstance(&SpStream, None, CLSCTX_ALL).unwrap();
            let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
            stream.BindToFile(PCWSTR(wide.as_ptr()), SPFM_OPEN_READONLY, None, None, 0).unwrap();
            let sapi = Sapi::with_input(&stream.cast().unwrap()).unwrap();
            let generation = GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
            let heard = sapi.once(generation, &(Arc::new(|h| println!("{h:?}")) as Sink)).unwrap();
            println!("final: {heard:?}");
            assert!(matches!(heard, Some(Heard::Said { .. })), "{heard:?}");
        }
    }

    /// Listens once on this machine's microphone, in this process, and prints what it heard
    /// (silence is fine). `cargo test -p wsm-agent live_listen -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_listen() {
        let (tx, rx) = channel::<Heard>();
        let tx = Mutex::new(tx);
        listen_here(Arc::new(move |h| {
            let _ = tx.lock().unwrap().send(h);
        }));
        while let Ok(h) = rx.recv_timeout(std::time::Duration::from_secs(20)) {
            println!("{h:?}");
            if !matches!(h, Heard::Listening | Heard::Hearing { .. }) {
                break;
            }
        }
    }
}
