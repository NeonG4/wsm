<script lang="ts">
  import { onMount } from 'svelte';
  import { ApiError, hub } from '../lib/hub.svelte';
  import type { AgentRun } from '../lib/protocol';

  /**
   * The Muse button: wakes Muse, an autonomous Claude Code agent with its own workshop folder
   * (~/muse) on this workstation, for a session of thinking and making things on its own.
   */
  interface MuseInfo {
    folder: string | null;
    sessions: number;
    running: string | null;
    /** A cut-off session the button picks up where it stopped. */
    unfinished?: number | null;
  }

  let info = $state<MuseInfo | null>(null);
  let busy = $state(false);
  let nudging = $state(false);
  let nudge = $state('');
  let error = $state<string | null>(null);

  async function load() {
    try {
      info = await hub.api<MuseInfo>('/api/muse');
    } catch {
      // Keep what's shown.
    }
  }

  onMount(() => {
    load();
    const timer = setInterval(() => {
      if (document.visibilityState === 'visible') load();
    }, 10000);
    return () => clearInterval(timer);
  });

  async function wake(fresh = false) {
    if (busy) return;
    busy = true;
    error = null;
    try {
      const run = await hub.api<AgentRun>('/api/muse', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ nudge: nudge.trim(), fresh }),
      });
      nudge = '';
      nudging = false;
      location.hash = `#/agent/${encodeURIComponent(run.id)}`;
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t wake Muse.';
      load();
    } finally {
      busy = false;
    }
  }
</script>

<div class="muse">
  {#if info?.running}
    <a class="btn thinking" href="#/agent/{encodeURIComponent(info.running)}">
      <span class="spark" aria-hidden="true">✦</span> Muse is thinking…
    </a>
  {:else}
    <div class="row">
      <button class="btn" disabled={busy} onclick={() => wake()}>
        <span class="spark" aria-hidden="true">✦</span>
        {busy ? 'Waking…' : info?.unfinished ? `Carry on #${info.unfinished}` : 'Muse'}
      </button>
      {#if !nudging}
        <button class="link" onclick={() => (nudging = true)}>add a nudge</button>
      {/if}
      {#if info?.unfinished && !busy}
        <button class="link" onclick={() => wake(true)}>start a new one</button>
      {/if}
    </div>
    {#if info?.unfinished}
      <p>Session #{info.unfinished} was cut off. Muse picks it up where it stopped.</p>
    {/if}
    {#if nudging}
      <input
        {@attach (el) => el.focus()}
        type="text"
        maxlength="500"
        placeholder="A direction for this session (optional)"
        bind:value={nudge}
        onkeydown={(e) => e.key === 'Enter' && wake()}
      />
    {/if}
  {/if}
  {#if error}<p class="error">{error}</p>{:else if info}
    <p>
      {info.sessions ? `${info.sessions} session${info.sessions === 1 ? '' : 's'}` : 'Never woken yet'}
    </p>
  {/if}
</div>

<style>
  .muse {
    margin: 10px 0 0;
    display: grid;
    gap: 6px;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 12px;
  }
  .btn {
    justify-self: start;
    display: inline-flex;
    align-items: center;
    gap: 8px;
    font: inherit;
    font-family: var(--font-display);
    font-size: 14px;
    font-weight: 600;
    letter-spacing: 0.12em;
    text-transform: uppercase;
    text-decoration: none;
    color: #0b1220;
    background: linear-gradient(120deg, var(--accent-2), var(--accent));
    border: 0;
    border-radius: var(--r-md);
    padding: 10px 18px;
    box-shadow: 0 0 18px -4px var(--accent-2);
    cursor: pointer;
  }
  .btn:disabled {
    opacity: 0.6;
  }
  .btn.thinking {
    color: var(--accent-2);
    background: rgba(176, 124, 255, 0.12);
    border: 1px solid var(--accent-2);
    animation: pulse 2.4s ease-in-out infinite;
  }
  .spark {
    font-size: 16px;
  }
  @keyframes pulse {
    50% {
      box-shadow: 0 0 22px -2px var(--accent-2);
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .btn.thinking {
      animation: none;
    }
  }
  .link {
    font: inherit;
    font-size: 13px;
    color: var(--muted);
    background: none;
    border: 0;
    padding: 4px 0;
    text-decoration: underline;
    cursor: pointer;
  }
  input {
    font: inherit;
    font-size: 16px;
    color: var(--text);
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 9px 12px;
    min-width: 0;
  }
  p {
    margin: 0;
    font-size: 13px;
    color: var(--muted);
    overflow-wrap: anywhere;
  }
  p.error {
    color: var(--bad);
  }
</style>
