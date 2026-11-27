import type { BatteryStats, Os, Presence } from './protocol';

export function bytes(n: number): string {
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) {
    n /= 1024;
    i++;
  }
  return `${n.toFixed(n >= 100 || i === 0 ? 0 : 1)} ${units[i]}`;
}

export function percent(n: number): string {
  return `${Math.round(n)}%`;
}

export function duration(secs: number): string {
  const d = Math.floor(secs / 86400);
  const h = Math.floor((secs % 86400) / 3600);
  const m = Math.floor((secs % 3600) / 60);
  if (d) return `${d}d ${h}h`;
  if (h) return `${h}h ${m}m`;
  if (m) return `${m}m`;
  return `${Math.floor(secs)}s`;
}

export function ago(ms: number, now: number): string {
  const secs = Math.max(0, (now - ms) / 1000);
  return secs < 5 ? 'just now' : `${duration(secs)} ago`;
}

export const presenceLabel: Record<Presence, string> = {
  online: 'Online',
  shut_down: 'Shut down',
  lost: 'Connection lost',
};

export const osTheme: Record<Os, { label: string; color: string }> = {
  windows: { label: 'Windows', color: '#4cc2ff' },
  macos: { label: 'macOS', color: '#d4d4d8' },
  linux: { label: 'Linux', color: '#f5b83d' },
  other: { label: 'Other', color: '#9aa3b2' },
};

/** Green → amber → red as usage rises. */
export function loadColor(pct: number): string {
  if (pct >= 90) return 'var(--bad)';
  if (pct >= 70) return 'var(--warn)';
  return 'var(--ok)';
}

/** "82% · charging, full in 40m" / "45% · 2h 10m left" / "100% · plugged in". */
export function batteryLabel(b: BatteryStats): string {
  const pct = `${Math.round(b.percent)}%`;
  const t = b.time_remaining_secs ? duration(b.time_remaining_secs) : null;
  if (b.charging) return t ? `${pct} · charging, full in ${t}` : `${pct} · charging`;
  if (b.plugged_in) return `${pct} · plugged in`;
  return t ? `${pct} · ${t} left` : pct;
}

/** 1536 → "1.5 KB/s" */
export function rate(bytesPerSec: number): string {
  return `${bytes(bytesPerSec)}/s`;
}

/** "NVIDIA GeForce RTX 4070 Laptop GPU" → "RTX 4070 Laptop GPU"; "Intel(R) Arc(TM) Graphics" → "Intel Arc Graphics" */
export function gpuName(name: string): string {
  return name
    .replace(/\((R|TM)\)/gi, '')
    .replace(/^NVIDIA GeForce /i, '')
    .replace(/^AMD Radeon\(TM\) /i, 'Radeon ')
    .replace(/\s+/g, ' ')
    .trim();
}
