import { ApiError, hub } from './hub.svelte';
import type { NewSchedule, Schedule, When } from './protocol';

/** Every schedule on the hub, shared by the panels that show or create them. */
class Schedules {
  list = $state<Schedule[]>([]);
  error = $state<string | null>(null);
  loaded = $state(false);

  async load() {
    try {
      this.list = await hub.api<Schedule[]>('/api/schedules');
      this.error = null;
    } catch (e) {
      // Older hubs have no schedules; show none rather than an error.
      this.error = e instanceof ApiError && e.status !== 404 ? e.message : null;
    } finally {
      this.loaded = true;
    }
  }

  forWorkstation(id: string) {
    return this.list.filter((s) => s.workstation_id === id);
  }

  async create(s: NewSchedule): Promise<Schedule> {
    const created = await hub.api<Schedule>('/api/schedules', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(s),
    });
    this.list = [...this.list, created];
    return created;
  }

  async setEnabled(id: string, enabled: boolean) {
    const updated = await hub.api<Schedule>(`/api/schedules/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ enabled }),
    });
    this.list = this.list.map((s) => (s.id === id ? updated : s));
  }

  async remove(id: string) {
    await hub.api(`/api/schedules/${encodeURIComponent(id)}`, { method: 'DELETE' });
    this.list = this.list.filter((s) => s.id !== id);
  }
}

export const schedules = new Schedules();

export const DAY_NAMES = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'];

/** "Once", "Every day at 23:00", "Mon–Fri at 07:30" (same wording as the hub). */
export function describeWhen(when: When): string {
  if (when.type === 'once') {
    return new Date(when.at_ms).toLocaleString([], { weekday: 'short', day: 'numeric', month: 'short', hour: 'numeric', minute: '2-digit' });
  }
  const d = [...new Set(when.days)].sort();
  const key = d.join(',');
  const which =
    key === '0,1,2,3,4,5,6' ? 'Every day' : key === '0,1,2,3,4' ? 'Mon–Fri' : key === '5,6' ? 'Weekends' : d.map((i) => DAY_NAMES[i]).join(', ');
  const hh = String(Math.floor(when.minute_of_day / 60)).padStart(2, '0');
  const mm = String(when.minute_of_day % 60).padStart(2, '0');
  return `${which} at ${hh}:${mm}`;
}

/** "today 23:00", "tomorrow 07:30", "Mon 23:00". */
export function describeNext(ms: number, now = Date.now()): string {
  const d = new Date(ms);
  const time = d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
  const day = (t: number) => new Date(t).toDateString();
  if (day(ms) === day(now)) return `today ${time}`;
  if (day(ms) === day(now + 86_400_000)) return `tomorrow ${time}`;
  if (ms - now < 6 * 86_400_000) return `${d.toLocaleDateString([], { weekday: 'short' })} ${time}`;
  return d.toLocaleString([], { day: 'numeric', month: 'short', hour: 'numeric', minute: '2-digit' });
}

/** The phone's time zone, which weekly schedules are kept in. */
export function localZone(): string {
  return Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
}

/** The next time the clock shows `hh:mm` (today if it's still ahead, otherwise tomorrow). */
export function nextAt(hhmm: string, now = new Date()): number {
  const [h, m] = hhmm.split(':').map(Number);
  const at = new Date(now);
  at.setHours(h, m, 0, 0);
  if (at.getTime() <= now.getTime()) at.setDate(at.getDate() + 1);
  return at.getTime();
}
