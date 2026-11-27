<script lang="ts">
  import { onMount } from 'svelte';
  import { ApiError, hub } from '../lib/hub.svelte';
  import { ago, bytes } from '../lib/format';
  import type { CheckupAnswer, UpdatesOverview, WorkstationView } from '../lib/protocol';

  /** Drive health, OS updates, disks filling up, and the agent's own version. */
  let { ws, now, online }: { ws: WorkstationView; now: number; online: boolean } = $props();

  let data = $state<CheckupAnswer | null>(null);
  let checking = $state(false);
  let error = $state<string | null>(null);
  let showUpdates = $state(false);
  let agentUpdate = $state<string | null>(null);
  let updating = $state(false);
  let updateNote = $state<string | null>(null);

  const base = $derived(`/api/workstations/${encodeURIComponent(ws.info.id)}`);

  onMount(() => {
    hub.api<CheckupAnswer>(`${base}/checkup`).then((d) => (data = d)).catch(() => {});
    hub
      .api<UpdatesOverview>('/api/updates')
      .then((u) => (agentUpdate = u.workstations.find((w) => w.workstation_id === ws.info.id)?.available ?? null))
      .catch(() => {});
  });

  async function checkNow() {
    checking = true;
    error = null;
    try {
      data = await hub.api<CheckupAnswer>(`${base}/checkup`, { method: 'POST' });
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t reach the hub.';
    } finally {
      checking = false;
    }
  }

  async function installUpdate() {
    updating = true;
    updateNote = null;
    try {
      const r = await hub.api<{ version: string }>(`${base}/update`, { method: 'POST' });
      updateNote = `Installed ${r.version}. ${ws.info.name} is restarting into it.`;
      agentUpdate = null;
    } catch (e) {
      updateNote = e instanceof ApiError ? e.message : 'Couldn’t reach the hub.';
    } finally {
      updating = false;
    }
  }

  const c = $derived(data?.checkup ?? null);
  const growing = $derived((data?.growth ?? []).filter((g) => g.week_bytes > 512 * 1024 * 1024));
</script>

<section class="panel">
  <div class="head">
    <h2>Health</h2>
    {#if online}
      <button class="small-btn" onclick={checkNow} disabled={checking}>{checking ? 'Checking… (up to 2 min)' : 'Check now'}</button>
    {/if}
  </div>
  {#if error}<p class="bad">{error}</p>{/if}

  {#if !c}
    <p class="muted">{online ? 'Not checked yet. The hub checks drives and updates every 6 hours.' : 'Not checked yet.'}</p>
  {:else}
    <p class="muted tiny">Checked {ago(c.checked_ms, now)}</p>
    <h3>Drives</h3>
    {#if c.drives_error}
      <p class="muted">{c.drives_error}</p>
    {:else if c.drives?.length}
      {#each c.drives as d (d.name)}
        <div class="row">
          <span class="name">{d.name}{d.media ? ` · ${d.media}` : ''}{d.size_bytes ? ` · ${bytes(d.size_bytes)}` : ''}</span>
          <span class:ok={d.healthy === true} class:bad={d.healthy === false}>{d.status}</span>
        </div>
        {#if d.wear_percent != null || d.temperature_c != null || d.power_on_hours != null}
          <p class="detail">
            {[
              d.wear_percent != null ? `${Math.round(d.wear_percent)}% of rated life used` : null,
              d.temperature_c != null ? `${Math.round(d.temperature_c)}°C` : null,
              d.power_on_hours != null ? `${Math.round(d.power_on_hours / 24)} days powered on` : null,
            ]
              .filter(Boolean)
              .join(' · ')}
          </p>
        {/if}
      {/each}
    {:else}
      <p class="muted">No drives reported.</p>
    {/if}

    <h3>Updates</h3>
    {#if c.updates_error}
      <p class="muted">{c.updates_error}</p>
    {:else if c.updates}
      {#if c.updates.reboot_required}
        <p class="bad">Restart needed to finish installing updates.{ws.capabilities.power.write ? ' Schedule one from the Controls tab.' : ''}</p>
      {/if}
      {#if c.updates.count === 0}
        <p class="ok">Up to date ({c.updates.source}).</p>
      {:else}
        <button class="link" onclick={() => (showUpdates = !showUpdates)} aria-expanded={showUpdates}>
          {c.updates.count} update{c.updates.count === 1 ? '' : 's'} waiting ({c.updates.source}) {showUpdates ? '▾' : '▸'}
        </button>
        {#if showUpdates}
          <ul>
            {#each c.updates.pending as t, i (i)}<li>{t}</li>{/each}
            {#if c.updates.count > c.updates.pending.length}<li class="muted">…and {c.updates.count - c.updates.pending.length} more</li>{/if}
          </ul>
        {/if}
      {/if}
      {#if c.updates.note}<p class="muted tiny">{c.updates.note}</p>{/if}
    {/if}
  {/if}

  {#if growing.length}
    <h3>Disk use this week</h3>
    {#each growing as g (g.mount)}
      <div class="row">
        <span class="name">{g.mount}</span>
        <span class:bad={g.notable}>+{bytes(g.week_bytes)} · {bytes(g.free_bytes)} free</span>
      </div>
    {/each}
    {#if ws.capabilities.files.read}<p class="muted tiny">Find what grew in the Files tab → Sizes.</p>{/if}
  {/if}

  <h3>Workstation Manager</h3>
  <div class="row">
    <span class="name">Agent v{ws.info.agent_version}</span>
    {#if agentUpdate && ws.capabilities.updates?.write && online}
      <button class="small-btn primary" onclick={installUpdate} disabled={updating}>{updating ? 'Installing…' : `Update to ${agentUpdate}`}</button>
    {:else if agentUpdate}
      <span class="muted">{agentUpdate} available</span>
    {/if}
  </div>
  {#if agentUpdate && !ws.capabilities.updates?.write}
    <p class="muted tiny">To install it from here, turn on Agent updates on {ws.info.name}'s settings page.</p>
  {/if}
  {#if updateNote}<p class="tiny">{updateNote}</p>{/if}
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
    align-items: center;
    gap: 8px;
  }
  h2 {
    font-size: 17px;
    margin: 0;
  }
  h3 {
    font-size: 12px;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--muted);
    margin: 14px 0 6px;
    font-weight: 600;
  }
  .row {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 10px;
    font-size: 14px;
    padding: 3px 0;
  }
  .name {
    overflow-wrap: anywhere;
  }
  .detail {
    margin: 0 0 4px;
    font-size: 13px;
    color: var(--muted);
  }
  .muted {
    color: var(--muted);
  }
  .tiny {
    font-size: 12px;
    margin: 4px 0 0;
  }
  p {
    margin: 4px 0;
    font-size: 14px;
  }
  .ok {
    color: var(--ok);
  }
  .bad {
    color: var(--bad);
  }
  ul {
    margin: 6px 0;
    padding-left: 18px;
    font-size: 13px;
  }
  .small-btn {
    font: inherit;
    font-size: 13px;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-radius: 999px;
    padding: 5px 12px;
    white-space: nowrap;
  }
  .small-btn.primary {
    background: var(--accent);
    border-color: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
    font-weight: 600;
  }
  .small-btn:disabled {
    opacity: 0.6;
  }
  .link {
    font: inherit;
    font-size: 14px;
    background: none;
    border: 0;
    padding: 2px 0;
    color: var(--accent);
  }
</style>
