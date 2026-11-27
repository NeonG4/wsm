// Claude Code remote: what's waiting for the phone (away mode), kept fresh while the app is open.

import { hub } from './hub.svelte';
import type { ClaudeOverview } from './protocol';

class ClaudeCode {
  overview = $state<ClaudeOverview | null>(null);
  #timer: ReturnType<typeof setInterval> | undefined;
  #fast = false;

  get asks() {
    return this.overview?.asks ?? [];
  }

  /** Any workstation where Claude Code is connected or can be answered. */
  get available() {
    return (this.overview?.workstations.length ?? 0) > 0;
  }

  async refresh() {
    if (!hub.paired || hub.status !== 'online') return;
    try {
      this.overview = await hub.api<ClaudeOverview>('/api/claude');
    } catch {
      // Older hub, or a hiccup: keep what's shown.
    }
  }

  /** Poll: every few seconds on the Claude Code page, less often elsewhere. */
  start(fast = false) {
    this.#fast = fast;
    clearInterval(this.#timer);
    this.refresh();
    this.#timer = setInterval(() => document.visibilityState === 'visible' && this.refresh(), this.#fast ? 3000 : 10000);
  }
}

export const claude = new ClaudeCode();
document.addEventListener('visibilitychange', () => document.visibilityState === 'visible' && claude.refresh());
