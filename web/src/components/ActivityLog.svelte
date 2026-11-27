<script lang="ts">
  import type { WorkstationView } from '../lib/protocol';
  import { ApiError, hub } from '../lib/hub.svelte';

  let { ws }: { ws: WorkstationView } = $props();

  let lines = $state<string[] | null>(null);
  let open = $state(false);
  let error = $state<string | null>(null);

  async function toggle() {
    open = !open;
    if (!open) return;
    error = null;
    try {
      lines = await hub.api<string[]>(`/api/workstations/${encodeURIComponent(ws.info.id)}/activity`);
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t load the activity log.';
    }
  }

  /** "2026-11-14 07:16:46Z opened terminal…" → local time + text */
  function split(line: string): [string, string] {
    const m = line.match(/^(\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2})Z (.*)$/);
    if (!m) return ['', line];
    const d = new Date(m[1].replace(' ', 'T') + 'Z');
    return [d.toLocaleString([], { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' }), m[2]];
  }
</script>

<section class="panel">
  <button class="head" onclick={toggle} aria-expanded={open}>
    <strong>Activity log</strong>
    <span class="muted">{open ? 'Hide' : 'Show'}</span>
  </button>
  {#if open}
    {#if error}
      <p class="error">{error}</p>
    {:else if lines === null}
      <p class="muted">Loading…</p>
    {:else if lines.length === 0}
      <p class="muted">Nothing yet. Terminals, controls, files and other phone actions show up here.</p>
    {:else}
      <ul>
        {#each lines as line, i (i)}
          {@const [when, what] = split(line)}
          <li><span class="when">{when}</span> {what}</li>
        {/each}
      </ul>
    {/if}
  {/if}
</section>

<style>
  .panel {
    background: var(--glass);
    border: 1px solid var(--line);
    border-radius: var(--r-lg);
    padding: 14px 16px;
    margin-bottom: 12px;
  }
  .head {
    display: flex;
    justify-content: space-between;
    width: 100%;
    font: inherit;
    color: inherit;
    background: none;
    border: 0;
    padding: 0;
  }
  ul {
    list-style: none;
    margin: 10px 0 0;
    padding: 0;
    max-height: 320px;
    overflow: auto;
    font-size: 13px;
  }
  li {
    padding: 6px 0;
    border-top: 1px solid var(--border);
  }
  .when {
    color: var(--muted);
    margin-right: 6px;
  }
  .muted {
    color: var(--muted);
    font-size: 14px;
  }
  .error {
    color: var(--bad);
    font-size: 14px;
  }
</style>
