// Push notifications on this phone: permission, subscription, and alert settings.

import { ApiError, hub } from './hub.svelte';
import { standardRules, type AlertPrefs, type AlertRules } from './protocol';
import { isIos, isStandalone } from './settings';

export type PushState = 'unsupported' | 'needs-install' | 'denied' | 'off' | 'on';

function urlB64ToBytes(b64: string): Uint8Array<ArrayBuffer> {
  const pad = '='.repeat((4 - (b64.length % 4)) % 4);
  const raw = atob((b64 + pad).replace(/-/g, '+').replace(/_/g, '/'));
  const out = new Uint8Array(new ArrayBuffer(raw.length));
  for (let i = 0; i < raw.length; i++) out[i] = raw.charCodeAt(i);
  return out;
}

class PushStore {
  state = $state<PushState>('off');
  prefs = $state<AlertPrefs | null>(null);
  busy = $state(false);
  error = $state<string | null>(null);

  async refresh() {
    this.error = null;
    if (!('serviceWorker' in navigator) || !('PushManager' in window) || !('Notification' in window)) {
      // iOS only offers push to Home Screen apps.
      this.state = isIos() && !isStandalone() ? 'needs-install' : 'unsupported';
      return;
    }
    if (Notification.permission === 'denied') {
      this.state = 'denied';
      return;
    }
    const reg = await navigator.serviceWorker.ready;
    const sub = await reg.pushManager.getSubscription();
    this.state = sub ? 'on' : 'off';
    if (hub.paired) {
      try {
        this.prefs = await hub.api<AlertPrefs>('/api/alerts');
      } catch {
        // Hub unreachable: settings load next time.
      }
    }
  }

  /** Must be called from a tap (iOS requires a user gesture for the permission prompt). */
  async enable() {
    this.busy = true;
    this.error = null;
    try {
      const permission = await Notification.requestPermission();
      if (permission !== 'granted') {
        this.state = permission === 'denied' ? 'denied' : 'off';
        return;
      }
      const { public_key } = await hub.api<{ public_key: string }>('/api/push/key');
      const reg = await navigator.serviceWorker.ready;
      let sub = await reg.pushManager.getSubscription();
      if (!sub) {
        sub = await reg.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: urlB64ToBytes(public_key) });
      }
      await hub.api('/api/push/subscribe', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(sub.toJSON()),
      });
      this.state = 'on';
      this.prefs = await hub.api<AlertPrefs>('/api/alerts');
    } catch (e) {
      this.error = e instanceof ApiError ? e.message : `Couldn’t turn on notifications: ${e instanceof Error ? e.message : e}`;
    } finally {
      this.busy = false;
    }
  }

  async disable() {
    this.busy = true;
    this.error = null;
    try {
      const reg = await navigator.serviceWorker.ready;
      const sub = await reg.pushManager.getSubscription();
      if (sub) {
        await hub
          .api('/api/push/subscribe', {
            method: 'DELETE',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ endpoint: sub.endpoint }),
          })
          .catch(() => {});
        await sub.unsubscribe();
      }
      this.state = 'off';
    } finally {
      this.busy = false;
    }
  }

  async test() {
    this.error = null;
    try {
      await hub.api('/api/push/test', { method: 'POST' });
    } catch (e) {
      this.error = e instanceof ApiError ? e.message : 'Couldn’t send a test.';
    }
  }

  async save(patch: Partial<AlertPrefs>) {
    if (!this.prefs) return;
    const next = { ...this.prefs, ...patch };
    this.prefs = next;
    try {
      this.prefs = await hub.api<AlertPrefs>('/api/alerts', {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(next),
      });
    } catch (e) {
      this.error = e instanceof ApiError ? e.message : 'Couldn’t save.';
    }
  }

  /** The rules in force for one workstation: its own, or the standard ones. */
  rulesFor(id: string): AlertRules | null {
    if (!this.prefs) return null;
    return this.prefs.workstations?.[id] ?? standardRules(this.prefs);
  }

  /** Change one workstation's rules (the first change gives it its own copy). */
  saveRules(id: string, patch: Partial<AlertRules>) {
    const current = this.rulesFor(id);
    if (!this.prefs || !current) return;
    return this.save({ workstations: { ...(this.prefs.workstations ?? {}), [id]: { ...current, ...patch } } });
  }

  /** Go back to the standard rules for this workstation. */
  resetRules(id: string) {
    if (!this.prefs) return;
    const { [id]: _gone, ...rest } = this.prefs.workstations ?? {};
    return this.save({ workstations: rest });
  }

  toggleMuted(id: string) {
    if (!this.prefs) return;
    const muted = this.prefs.muted.includes(id) ? this.prefs.muted.filter((m) => m !== id) : [...this.prefs.muted, id];
    return this.save({ muted });
  }
}

export const push = new PushStore();
