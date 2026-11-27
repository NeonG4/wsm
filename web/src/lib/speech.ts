/**
 * Reading replies aloud with the best voice this device has.
 *
 * Browsers list every installed voice, from natural-sounding neural ones ("Ava (Premium)",
 * "Microsoft Aria Online (Natural)", "Google US English") to robotic and novelty ones ("Fred",
 * "Bubbles"), and the default is often one of the worst. We rank them, let the user pick, and
 * clean up the text (markdown, links, emoji) so it reads naturally.
 */

const PREF_KEY = 'wsm.voice.v1';

/** Old formant voices and macOS/iOS novelty voices: robotic, never picked automatically. */
const NOVELTY =
  /\b(albert|bad news|bahh|bells|boing|bubbles|cellos|good news|jester|organ|superstar|trinoids|whisper|wobble|zarvox|fred|junior|ralph|kathy|grandma|grandpa|rocko|shelley|flo|eddy|reed|sandy|deranged|hysterical|pipe organ)\b/i;
/** Apple voices that sound good even in their compact form. */
const NICE = /\b(ava|zoe|evan|nathan|noelle|samantha|allison|susan|tom|serena|daniel|karen|moira|tessa|aaron|nicky)\b/i;

let cached: SpeechSynthesisVoice[] = [];

function synth(): SpeechSynthesis | undefined {
  return typeof window !== 'undefined' ? window.speechSynthesis : undefined;
}

/** Voices, once the browser has loaded them (Chrome and Safari fill the list asynchronously). */
export function loadVoices(): Promise<SpeechSynthesisVoice[]> {
  const s = synth();
  if (!s) return Promise.resolve([]);
  const now = s.getVoices();
  if (now.length) return Promise.resolve((cached = now));
  return new Promise((resolve) => {
    const done = () => {
      s.removeEventListener('voiceschanged', done);
      resolve((cached = s.getVoices()));
    };
    s.addEventListener('voiceschanged', done);
    setTimeout(done, 1500);
  });
}

export function quality(v: SpeechSynthesisVoice): 'premium' | 'enhanced' | 'standard' {
  if (/premium|neural|natural/i.test(v.name)) return 'premium';
  if (/enhanced|online|google/i.test(v.name)) return 'enhanced';
  return 'standard';
}

function score(v: SpeechSynthesisVoice, lang: string): number {
  const want = lang.toLowerCase();
  const have = v.lang.toLowerCase().replace('_', '-');
  let s = 0;
  if (have === want) s += 50;
  else if (have.split('-')[0] === want.split('-')[0]) s += 30;
  else return -1000;
  if (NOVELTY.test(v.name)) return -500;
  s += { premium: 45, enhanced: 30, standard: 0 }[quality(v)];
  if (NICE.test(v.name)) s += 10;
  if (v.default) s += 3;
  return s;
}

/** This device's voices for `lang`, best first. */
export function rankedVoices(lang = navigator.language || 'en-US'): SpeechSynthesisVoice[] {
  return cached
    .map((v) => ({ v, s: score(v, lang) }))
    .filter((x) => x.s > -500)
    .sort((a, b) => b.s - a.s)
    .map((x) => x.v);
}

export function preferredVoiceName(): string {
  try {
    return localStorage.getItem(PREF_KEY) ?? '';
  } catch {
    return '';
  }
}

export function setPreferredVoice(name: string) {
  try {
    if (name) localStorage.setItem(PREF_KEY, name);
    else localStorage.removeItem(PREF_KEY);
  } catch {
    // per-device convenience only
  }
}

/** The voice to read with: the one the user picked, else the best one here. */
export function chosenVoice(): SpeechSynthesisVoice | undefined {
  const name = preferredVoiceName();
  return (name && cached.find((v) => v.name === name)) || rankedVoices()[0];
}

/** Text as it should be heard: no markdown, code blocks, links or emoji. */
export function speakable(text: string): string {
  return text
    .replace(/```[\s\S]*?```/g, ' (code omitted) ')
    .replace(/`([^`]+)`/g, '$1')
    .replace(/!\[[^\]]*\]\([^)]*\)/g, '')
    .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
    .replace(/https?:\/\/\S+/g, 'a link')
    .replace(/^\s{0,3}#{1,6}\s+/gm, '')
    .replace(/^\s*[-*+]\s+/gm, '')
    .replace(/(\*\*|__|\*|_|~~)(\S[\s\S]*?\S|\S)\1/g, '$2')
    .replace(/\p{Extended_Pictographic}️?/gu, '')
    .replace(/\s*\n+\s*/g, '. ')
    .replace(/\.\s*\./g, '.')
    .replace(/\s{2,}/g, ' ')
    .trim();
}

/** Sentences grouped into chunks: long utterances get cut off or stall in some browsers. */
function chunks(text: string, max = 220): string[] {
  const sentences = text.match(/[^.!?]+[.!?]+["')\]]*\s*|[^.!?]+$/g) ?? [text];
  const out: string[] = [];
  let cur = '';
  for (const s of sentences) {
    if (cur && (cur + s).length > max) {
      out.push(cur.trim());
      cur = '';
    }
    cur += s;
  }
  if (cur.trim()) out.push(cur.trim());
  return out;
}

/** Read `text` aloud. `onState` hears when speaking starts and stops. */
export function speak(text: string, onState?: (speaking: boolean) => void) {
  const s = synth();
  if (!s) return;
  s.cancel();
  const parts = chunks(speakable(text));
  if (!parts.length) return;
  const voice = chosenVoice();
  parts.forEach((part, i) => {
    const u = new SpeechSynthesisUtterance(part);
    if (voice) {
      u.voice = voice;
      u.lang = voice.lang;
    } else {
      u.lang = navigator.language || 'en-US';
    }
    u.rate = 1;
    u.pitch = 1;
    if (i === 0) u.onstart = () => onState?.(true);
    if (i === parts.length - 1) {
      u.onend = () => onState?.(false);
    }
    u.onerror = () => onState?.(false);
    s.speak(u);
  });
  // Chrome sometimes leaves the queue paused after cancel().
  s.resume();
}

export function isApple(): boolean {
  return /iPhone|iPad|Macintosh/.test(navigator.userAgent);
}
