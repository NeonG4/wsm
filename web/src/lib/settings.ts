// Per-phone settings in localStorage. Storage can be unavailable (private mode) or wiped by
// iOS, so every access is guarded and the app treats missing data as "not paired".

const KEY = 'wsm.settings.v1';

export interface Settings {
  /** Hub base URL, e.g. https://desk.tail1234.ts.net. Empty = same origin (local dev). */
  hubUrl: string;
  token: string | null;
  deviceId: string | null;
  deviceName: string | null;
  /** Watchdog Worker URL (learned from the hub) for diagnosing an unreachable hub. */
  watchdogUrl?: string | null;
}

const EMPTY: Settings = { hubUrl: '', token: null, deviceId: null, deviceName: null, watchdogUrl: null };

export function loadSettings(): Settings {
  try {
    const raw = localStorage.getItem(KEY);
    return raw ? { ...EMPTY, ...JSON.parse(raw) } : { ...EMPTY };
  } catch {
    return { ...EMPTY };
  }
}

export function saveSettings(s: Settings) {
  try {
    localStorage.setItem(KEY, JSON.stringify(s));
  } catch {
    // Not persisted; the phone will need to pair again next launch.
  }
}

/** Accept "desk.tail1234.ts.net", "https://desk.tail1234.ts.net/" etc. */
export function normalizeHubUrl(input: string): string {
  let url = input.trim().replace(/\/+$/, '');
  if (!url) return '';
  if (!/^https?:\/\//i.test(url)) url = `https://${url}`;
  return url;
}

export function isIos(): boolean {
  return (
    /iPhone|iPad|iPod/.test(navigator.userAgent) ||
    // iPadOS reports itself as a Mac.
    (navigator.userAgent.includes('Macintosh') && navigator.maxTouchPoints > 1)
  );
}

export function isStandalone(): boolean {
  return (
    window.matchMedia('(display-mode: standalone)').matches ||
    (navigator as Navigator & { standalone?: boolean }).standalone === true
  );
}
