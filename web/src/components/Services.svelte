<script lang="ts">
  import type { ServiceInfo, WorkstationView } from '../lib/protocol';
  import { ApiError, hub } from '../lib/hub.svelte';

  let { ws, hubOnline }: { ws: WorkstationView; hubOnline: boolean } = $props();

  type Filter = 'running' | 'stopped' | 'all';
  const MAX_ROWS = 80;

  let list = $state<ServiceInfo[] | null>(null);
  let error = $state<string | null>(null);
  let notice = $state<{ text: string; error: boolean } | null>(null);
  let query = $state('');
  let filter = $state<Filter>('running');
  let open = $state<string | null>(null);
  let busy = $state<string | null>(null);

  const online = $derived(hubOnline && ws.presence === 'online');
  const base = $derived(`/api/workstations/${encodeURIComponent(ws.info.id)}/services`);

  async function load() {
    error = null;
    try {
      list = await hub.api<ServiceInfo[]>(base);
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t load services.';
    }
  }

  $effect(() => {
    if (online) load();
  });

  const shown = $derived.by(() => {
    if (!list) return [];
    const q = query.trim().toLowerCase();
    return list.filter(
      (s) =>
        (filter === 'all' || (filter === 'running') === s.running) &&
        (!q || s.name.toLowerCase().includes(q) || s.id.toLowerCase().includes(q)),
    );
  });
  const containers = $derived(shown.filter((s) => s.kind === 'docker'));
  const services = $derived(shown.filter((s) => s.kind === 'system'));

  async function act(s: ServiceInfo, action: 'start' | 'stop' | 'restart') {
    busy = `${s.kind}:${s.id}`;
    notice = null;
    try {
      await hub.api(`${base}/action`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ kind: s.kind, id: s.id, action }),
      });
      notice = { text: `${s.name}: ${action === 'stop' ? 'stopped' : action === 'start' ? 'started' : 'restarted'}.`, error: false };
      await load();
    } catch (e) {
      notice = { text: e instanceof ApiError ? e.message : 'That didn’t work.', error: true };
    } finally {
      busy = null;
    }
  }
</script>

{#snippet rows(items: ServiceInfo[])}
  <ul>
    {#each items.slice(0, MAX_ROWS) as s (s.kind + s.id)}
      {@const key = `${s.kind}:${s.id}`}
      <li>
        <button class="row" onclick={() => (open = open === key ? null : key)} aria-expanded={open === key}>
          <span class="dot" class:on={s.running}></span>
          <span class="name">{s.name}</span>
          <span class="state">{s.state}</span>
        </button>
        {#if open === key}
          <div class="detail">
            {#if s.detail}<p>{s.detail}</p>{/if}
            <div class="acts">
              {#if !ws.capabilities.services.write}
                <span class="muted">Starting and stopping is turned off on {ws.info.name}.</span>
              {:else if s.running}
                <button disabled={busy !== null} onclick={() => act(s, 'restart')}>Restart</button>
                <button class="danger" disabled={busy !== null} onclick={() => act(s, 'stop')}>Stop</button>
              {:else}
                <button class="go" disabled={busy !== null} onclick={() => act(s, 'start')}>Start</button>
              {/if}
              {#if busy === key}<span class="muted">Working…</span>{/if}
            </div>
          </div>
        {/if}
      </li>
    {/each}
  </ul>
  {#if items.length > MAX_ROWS}<p class="muted small">Showing {MAX_ROWS} of {items.length}. Search to narrow it down.</p>{/if}
{/snippet}

{#if !online}
  <p class="empty">Services are available while the workstation is online.</p>
{:else}
  <div class="controls">
    <input type="search" bind:value={query} placeholder="Search services and containers" autocapitalize="off" autocorrect="off" spellcheck="false" />
    <div class="chips">
      {#each [['running', 'Running'], ['stopped', 'Stopped'], ['all', 'All']] as [id, label] (id)}
        <button class:on={filter === id} onclick={() => (filter = id as Filter)}>{label}</button>
      {/each}
      <button class="refresh" onclick={load}>Refresh</button>
    </div>
  </div>

  {#if notice}<p class="notice" class:error={notice.error}>{notice.text}</p>{/if}
  {#if error}<p class="error">{error}</p>{/if}

  {#if list === null && !error}
    <p class="empty">Loading services…</p>
  {:else if list}
    {#if containers.length}
      <h2>Docker containers</h2>
      {@render rows(containers)}
    {/if}
    {#if services.length}
      <h2>Services</h2>
      {@render rows(services)}
    {/if}
    {#if !containers.length && !services.length}
      <p class="empty">Nothing matches.</p>
    {/if}
  {/if}
{/if}

<style>
  .controls {
    display: grid;
    gap: 8px;
    margin-bottom: 12px;
  }
  input {
    font: inherit;
    font-size: 16px;
    color: var(--text);
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 10px 12px;
    width: 100%;
  }
  .chips {
    display: flex;
    gap: 6px;
  }
  .chips button {
    font: inherit;
    font-size: 14px;
    color: var(--muted);
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 999px;
    padding: 6px 12px;
  }
  .chips button.on {
    color: var(--text);
    border-color: var(--accent);
    background: var(--accent-soft);
  }
  .chips .refresh {
    margin-left: auto;
  }
  h2 {
    font-size: 13px;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--muted);
    margin: 14px 0 6px;
    font-weight: 600;
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    overflow: hidden;
  }
  li + li {
    border-top: 1px solid var(--border);
  }
  .row {
    display: flex;
    align-items: center;
    gap: 10px;
    width: 100%;
    font: inherit;
    color: inherit;
    background: none;
    border: 0;
    padding: 11px 14px;
    text-align: left;
  }
  .dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: var(--muted);
    flex-shrink: 0;
  }
  .dot.on {
    background: var(--ok);
  }
  .name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .state {
    color: var(--muted);
    font-size: 13px;
    flex-shrink: 0;
  }
  .detail {
    padding: 0 14px 12px;
    font-size: 13px;
    color: var(--muted);
  }
  .detail p {
    margin: 0 0 8px;
    overflow-wrap: anywhere;
  }
  .acts {
    display: flex;
    gap: 8px;
    align-items: center;
  }
  .acts button {
    font: inherit;
    font-size: 14px;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    padding: 6px 12px;
  }
  .acts .danger {
    color: var(--bad);
  }
  .acts .go {
    color: var(--ok);
  }
  .muted {
    color: var(--muted);
  }
  .small {
    font-size: 13px;
    text-align: center;
  }
  .empty {
    color: var(--muted);
    text-align: center;
    padding: 32px 16px;
  }
  .error {
    color: var(--bad);
    font-size: 14px;
  }
  .notice {
    font-size: 14px;
    background: var(--accent-soft);
    border-radius: var(--r-md);
    padding: 8px 12px;
  }
  .notice.error {
    background: color-mix(in srgb, var(--bad) 15%, var(--bg));
    color: var(--bad);
  }
</style>
