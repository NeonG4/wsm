<script lang="ts">
  import type { ProcessInfo, WorkstationView } from '../lib/protocol';
  import { ApiError, hub } from '../lib/hub.svelte';
  import { ago, bytes } from '../lib/format';
  import { push } from '../lib/push.svelte';

  let { ws, hubOnline }: { ws: WorkstationView; hubOnline: boolean } = $props();

  type Filter = 'app' | 'background' | 'all';
  type Sort = 'cpu' | 'mem' | 'name';
  const POLL_MS = 3000;
  const MAX_ROWS = 100;

  let filter = $state<Filter>('app');
  let sort = $state<Sort>('cpu');
  let query = $state('');
  let list = $state<ProcessInfo[] | null>(null);
  let error = $state<string | null>(null);
  let updatedAt = $state(0);
  let expanded = $state<string | null>(null);
  /** Pending confirmation: one pid, or every pid in a group. */
  let confirm = $state<{ pids: number[]; label: string } | null>(null);
  let busy = $state(false);
  let notice = $state<string | null>(null);

  const online = $derived(hubOnline && ws.presence === 'online');
  const canKill = $derived(ws.capabilities.processes.write);
  const base = $derived(`/api/workstations/${encodeURIComponent(ws.info.id)}/processes`);

  async function load() {
    try {
      list = await hub.api<ProcessInfo[]>(base);
      error = null;
      updatedAt = Date.now();
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t load processes.';
    }
  }

  // Poll while the workstation is online and the app is in front.
  $effect(() => {
    if (!online) return;
    load();
    const timer = setInterval(() => document.visibilityState === 'visible' && load(), POLL_MS);
    return () => clearInterval(timer);
  });

  interface Group {
    key: string;
    name: string;
    procs: ProcessInfo[];
    cpu: number;
    mem: number;
  }

  const counts = $derived({
    app: list?.filter((p) => p.kind === 'app').length ?? 0,
    background: list?.filter((p) => p.kind === 'background').length ?? 0,
    all: list?.length ?? 0,
  });

  const groups = $derived.by(() => {
    if (!list) return [];
    const q = query.trim().toLowerCase();
    const matching = list.filter(
      (p) =>
        (filter === 'all' || p.kind === filter) &&
        (!q ||
          p.name.toLowerCase().includes(q) ||
          String(p.pid) === q ||
          (p.command?.toLowerCase().includes(q) ?? false)),
    );
    // Group same-name processes (30 × chrome.exe → one row), like Task Manager does.
    const byName = new Map<string, Group>();
    for (const p of matching) {
      const key = p.name.toLowerCase();
      const g = byName.get(key) ?? { key, name: p.name, procs: [], cpu: 0, mem: 0 };
      g.procs.push(p);
      g.cpu += p.cpu_percent;
      g.mem += p.mem_bytes;
      byName.set(key, g);
    }
    const out = [...byName.values()];
    for (const g of out) g.procs.sort((a, b) => b.cpu_percent - a.cpu_percent || b.mem_bytes - a.mem_bytes);
    out.sort((a, b) =>
      sort === 'name'
        ? a.name.localeCompare(b.name, undefined, { sensitivity: 'base' })
        : sort === 'mem'
          ? b.mem - a.mem
          : b.cpu - a.cpu || b.mem - a.mem,
    );
    return out;
  });

  function displayName(name: string) {
    // "chrome.exe" → "chrome": the extension is noise on Windows.
    return name.replace(/\.exe$/i, '');
  }

  /** pid → process name, for "notify me when it ends" requests already made. */
  let watching = $state<Record<number, boolean>>({});

  async function watchProcess(p: ProcessInfo) {
    notice = null;
    try {
      await hub.api(`${base}/${p.pid}/watch`, { method: 'POST' });
      watching[p.pid] = true;
      notice = `You'll get a notification when ${displayName(p.name)} ends.`;
    } catch (e) {
      notice = e instanceof ApiError ? e.message : 'Couldn’t watch that process.';
    }
  }

  async function endProcesses(pids: number[]) {
    busy = true;
    notice = null;
    const failures: string[] = [];
    for (const pid of pids) {
      try {
        await hub.api(`${base}/${pid}/kill`, { method: 'POST' });
      } catch (e) {
        failures.push(e instanceof ApiError ? e.message : `PID ${pid}: failed`);
      }
    }
    busy = false;
    confirm = null;
    const ended = pids.length - failures.length;
    notice = failures.length
      ? `${ended ? `Ended ${ended}. ` : ''}${failures[0]}`
      : pids.length === 1
        ? 'Process ended.'
        : `Ended ${pids.length} processes.`;
    await load();
  }
</script>

{#if !online}
  <p class="empty">The process list is available while the workstation is online.</p>
{:else}
  <div class="controls">
    <input
      class="search"
      type="search"
      placeholder="Search name, PID or command"
      bind:value={query}
      autocapitalize="off"
      autocorrect="off"
      spellcheck="false"
    />
    <div class="chips" role="tablist" aria-label="Which processes">
      <button role="tab" aria-selected={filter === 'app'} class:on={filter === 'app'} onclick={() => (filter = 'app')}>
        Apps <span>{counts.app}</span>
      </button>
      <button
        role="tab"
        aria-selected={filter === 'background'}
        class:on={filter === 'background'}
        onclick={() => (filter = 'background')}
      >
        Background <span>{counts.background}</span>
      </button>
      <button role="tab" aria-selected={filter === 'all'} class:on={filter === 'all'} onclick={() => (filter = 'all')}>
        All <span>{counts.all}</span>
      </button>
    </div>
    <div class="sortbar">
      <span class="muted">Sort</span>
      {#each [['cpu', 'CPU'], ['mem', 'Memory'], ['name', 'Name']] as [id, label] (id)}
        <button class:on={sort === id} onclick={() => (sort = id as Sort)}>{label}</button>
      {/each}
      <span class="muted updated">{updatedAt ? `updated ${ago(updatedAt, hub.now)}` : ''}</span>
    </div>
  </div>

  {#if notice}
    <p class="notice" role="status">{notice}</p>
  {/if}
  {#if error}
    <p class="error" role="alert">{error}</p>
  {/if}

  {#if list === null && !error}
    <p class="empty">Loading processes…</p>
  {:else if groups.length === 0 && list}
    <p class="empty">
      {query ? 'Nothing matches that search.' : filter === 'app' ? 'No apps with open windows right now.' : 'Nothing here.'}
    </p>
  {:else}
    <ul class="list">
      {#each groups.slice(0, MAX_ROWS) as g (g.key)}
        {@const open = expanded === g.key}
        <li class:open>
          <button class="row" onclick={() => (expanded = open ? null : g.key)} aria-expanded={open}>
            <span class="name">
              {displayName(g.name)}
              {#if g.procs.length > 1}<span class="count">×{g.procs.length}</span>{/if}
            </span>
            <span class="num cpu" class:hot={g.cpu >= 50}>{g.cpu.toFixed(g.cpu < 10 ? 1 : 0)}%</span>
            <span class="num mem">{bytes(g.mem)}</span>
          </button>

          {#if open}
            <div class="detail">
              {#each g.procs as p (p.pid)}
                <div class="proc">
                  <div class="proc-head">
                    <span class="mono">PID {p.pid}</span>
                    {#if p.user}<span class="muted">{p.user}</span>{/if}
                    <span class="spacer"></span>
                    <span class="num">{p.cpu_percent.toFixed(1)}%</span>
                    <span class="num">{bytes(p.mem_bytes)}</span>
                  </div>
                  {#if p.command}<code class="cmd">{p.command}</code>{/if}
                  {#if push.state === 'on'}
                    <button class="watch" disabled={watching[p.pid]} onclick={() => watchProcess(p)}>
                      {watching[p.pid] ? 'Watching: you’ll be notified' : 'Notify me when it ends'}
                    </button>
                  {/if}
                  {#if canKill}
                    {#if confirm?.pids.length === 1 && confirm.pids[0] === p.pid}
                      <div class="confirm">
                        <span>End {displayName(p.name)} (PID {p.pid})? Unsaved work in it will be lost.</span>
                        <button class="danger" disabled={busy} onclick={() => endProcesses([p.pid])}>
                          {busy ? 'Ending…' : 'End'}
                        </button>
                        <button disabled={busy} onclick={() => (confirm = null)}>Cancel</button>
                      </div>
                    {:else}
                      <button class="end" onclick={() => (confirm = { pids: [p.pid], label: p.name })}>End process</button>
                    {/if}
                  {/if}
                </div>
              {/each}

              {#if canKill && g.procs.length > 1}
                {#if confirm && confirm.pids.length > 1 && confirm.label === g.key}
                  <div class="confirm">
                    <span>End all {g.procs.length} {displayName(g.name)} processes?</span>
                    <button class="danger" disabled={busy} onclick={() => endProcesses(g.procs.map((p) => p.pid))}>
                      {busy ? 'Ending…' : 'End all'}
                    </button>
                    <button disabled={busy} onclick={() => (confirm = null)}>Cancel</button>
                  </div>
                {:else}
                  <button class="end" onclick={() => (confirm = { pids: g.procs.map((p) => p.pid), label: g.key })}>
                    End all {g.procs.length}
                  </button>
                {/if}
              {/if}
              {#if !canKill}
                <p class="muted small">Ending processes is turned off on this workstation (tray icon → Open settings).</p>
              {/if}
            </div>
          {/if}
        </li>
      {/each}
    </ul>
    {#if groups.length > MAX_ROWS}
      <p class="muted small center">Showing {MAX_ROWS} of {groups.length}. Search to narrow it down.</p>
    {/if}
  {/if}
{/if}

<style>
  .controls {
    display: grid;
    gap: 10px;
    margin-bottom: 12px;
  }
  .search {
    font: inherit;
    font-size: 16px; /* no iOS zoom */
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
  .chips button,
  .sortbar button {
    font: inherit;
    font-size: 14px;
    color: var(--muted);
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 999px;
    padding: 6px 12px;
  }
  .chips button span {
    opacity: 0.7;
    font-variant-numeric: tabular-nums;
  }
  .chips button.on,
  .sortbar button.on {
    color: var(--text);
    border-color: var(--accent);
    background: var(--accent-soft);
  }
  .sortbar {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 13px;
  }
  .sortbar button {
    font-size: 13px;
    padding: 4px 10px;
  }
  .updated {
    margin-left: auto;
  }
  .list {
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
    display: grid;
    grid-template-columns: 1fr 64px 76px;
    gap: 8px;
    align-items: center;
    width: 100%;
    background: none;
    border: 0;
    color: inherit;
    font: inherit;
    text-align: left;
    padding: 12px 14px;
  }
  li.open .row {
    background: var(--surface-active);
  }
  .name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 500;
  }
  .count {
    color: var(--muted);
    font-weight: 400;
    font-size: 13px;
    margin-left: 4px;
  }
  .num {
    text-align: right;
    font-variant-numeric: tabular-nums;
    font-size: 14px;
  }
  .cpu.hot {
    color: var(--warn);
  }
  .mem {
    color: var(--muted);
  }
  .detail {
    padding: 4px 14px 12px;
    display: grid;
    gap: 10px;
    background: var(--surface-active);
  }
  .proc {
    display: grid;
    gap: 6px;
    padding-top: 8px;
    border-top: 1px dashed var(--border);
  }
  .proc-head {
    display: flex;
    gap: 10px;
    align-items: baseline;
    font-size: 13px;
  }
  .spacer {
    flex: 1;
  }
  .mono,
  .cmd {
    font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  }
  .cmd {
    font-size: 12px;
    color: var(--muted);
    overflow-wrap: anywhere;
  }
  .watch {
    font: inherit;
    font-size: 14px;
    justify-self: start;
    background: none;
    color: var(--accent);
    border: 1px solid color-mix(in srgb, var(--accent) 40%, transparent);
    border-radius: var(--r-sm);
    padding: 6px 12px;
  }
  .end,
  .confirm button {
    font: inherit;
    font-size: 14px;
    justify-self: start;
    background: none;
    color: var(--bad);
    border: 1px solid color-mix(in srgb, var(--bad) 40%, transparent);
    border-radius: var(--r-sm);
    padding: 6px 12px;
  }
  .confirm {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 8px;
    font-size: 13px;
  }
  .confirm span {
    flex-basis: 100%;
  }
  .confirm button:last-child {
    color: var(--text);
    border-color: var(--border);
  }
  .confirm button.danger {
    background: var(--bad);
    color: #fff;
    border-color: var(--bad);
  }
  .muted {
    color: var(--muted);
  }
  .small {
    font-size: 13px;
    margin: 0;
  }
  .center {
    text-align: center;
    margin-top: 10px;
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
</style>
