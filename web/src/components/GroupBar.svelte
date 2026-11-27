<script lang="ts">
  import { onMount } from 'svelte';
  import { groups } from '../lib/groups.svelte';
  import { ApiError, hub } from '../lib/hub.svelte';
  import type { Control, GroupOutcome } from '../lib/protocol';

  /** Group chips that filter the home screen, and "do this on all of them". */
  onMount(() => groups.refresh());

  let sheet = $state(false);
  let busy = $state<string | null>(null);
  let result = $state<{ text: string; error: boolean } | null>(null);
  let confirm = $state<{ label: string; control: Control } | null>(null);

  const label = $derived(groups.current?.name ?? 'All workstations');

  const ACTIONS: { label: string; control: Control; risky?: boolean }[] = [
    { label: 'Lock', control: { action: 'lock' } },
    { label: 'Display off', control: { action: 'display_off' } },
    { label: 'Mute / unmute', control: { action: 'toggle_mute' } },
    { label: 'Pause / play', control: { action: 'media_play_pause' } },
    { label: 'Sleep', control: { action: 'sleep' }, risky: true },
    { label: 'Restart', control: { action: 'restart', delay_secs: 0 }, risky: true },
    { label: 'Shut down', control: { action: 'shutdown', delay_secs: 0 }, risky: true },
  ];

  async function run(a: { label: string; control: Control }) {
    confirm = null;
    busy = a.label;
    result = null;
    try {
      const out = await hub.api<GroupOutcome[]>(`/api/groups/${encodeURIComponent(groups.selected ?? 'all')}/control`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(a.control),
      });
      const ok = out.filter((o) => o.ok).map((o) => o.name);
      const not = out.filter((o) => !o.ok).map((o) => `${o.name}: ${o.message ?? 'didn’t work'}`);
      result = {
        text: [ok.length ? `${a.label}: ${ok.join(', ')}.` : 'Nothing was done.', ...not].join(' '),
        error: ok.length === 0,
      };
    } catch (e) {
      result = { text: e instanceof ApiError ? e.message : 'Couldn’t reach the hub.', error: true };
    } finally {
      busy = null;
    }
  }
</script>

{#if hub.workstations.length > 1}
  <div class="bar">
    <div class="chips" role="group" aria-label="Show">
      <button class:active={groups.selected === null} onclick={() => (groups.selected = null)}>All</button>
      {#each groups.list as g (g.id)}
        <button class:active={groups.selected === g.id} onclick={() => (groups.selected = g.id)}>{g.name}</button>
      {/each}
    </div>
    <button class="act" onclick={() => ((sheet = true), (result = null))} aria-label="Actions for {label}">⋯</button>
  </div>
{/if}

{#if sheet}
  <div class="backdrop" role="presentation" onclick={() => (sheet = false)}></div>
  <div class="sheet" role="dialog" aria-modal="true" aria-label="Actions for {label}">
    <h2>{label}</h2>
    {#if confirm}
      <p>{confirm.label} every workstation in {label}?</p>
      <div class="row">
        <button class="danger" onclick={() => run(confirm!)}>{confirm.label}</button>
        <button onclick={() => (confirm = null)}>Cancel</button>
      </div>
    {:else}
      <div class="grid">
        {#each ACTIONS as a (a.label)}
          <button disabled={busy !== null} onclick={() => (a.risky ? (confirm = a) : run(a))}>{busy === a.label ? 'Working…' : a.label}</button>
        {/each}
      </div>
    {/if}
    {#if result}<p class:error={result.error} class="result">{result.text}</p>{/if}
    <p class="muted">Offline workstations, and ones with that switch off, are skipped. Groups are edited in Settings.</p>
    <button class="done" onclick={() => (sheet = false)}>Done</button>
  </div>
{/if}

<style>
  .bar {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-bottom: 12px;
  }
  .chips {
    flex: 1;
    display: flex;
    gap: 6px;
    overflow-x: auto;
    scrollbar-width: none;
  }
  .chips::-webkit-scrollbar {
    display: none;
  }
  .chips button,
  .act {
    font: inherit;
    font-size: 14px;
    color: var(--muted);
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 999px;
    padding: 6px 12px;
    white-space: nowrap;
  }
  .chips button.active {
    color: var(--text);
    background: var(--surface-active);
    border-color: var(--accent);
  }
  .act {
    color: var(--text);
    font-weight: 700;
  }
  .backdrop {
    position: fixed;
    inset: 0;
    background: rgba(0, 0, 0, 0.5);
    z-index: 20;
  }
  .sheet {
    position: fixed;
    left: 0;
    right: 0;
    bottom: 0;
    max-width: 640px;
    margin: 0 auto;
    background: var(--surface);
    border-top: 1px solid var(--border);
    border-radius: var(--r-lg) var(--r-lg) 0 0;
    padding: 18px 16px calc(18px + env(safe-area-inset-bottom));
    z-index: 21;
    display: grid;
    gap: 12px;
  }
  h2 {
    margin: 0;
    font-size: 18px;
  }
  p {
    margin: 0;
  }
  .grid {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 8px;
  }
  .row {
    display: flex;
    gap: 8px;
  }
  .sheet button {
    font: inherit;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 11px 14px;
  }
  .sheet button:disabled {
    opacity: 0.5;
  }
  .sheet .danger {
    background: var(--bad);
    border-color: var(--bad);
    color: #1a0b0b;
    font-weight: 600;
  }
  .result {
    font-size: 14px;
    color: var(--ok);
  }
  .result.error {
    color: var(--bad);
  }
  .muted {
    font-size: 13px;
    color: var(--muted);
  }
</style>
