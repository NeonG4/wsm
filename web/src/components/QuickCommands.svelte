<script lang="ts">
  import { onMount } from 'svelte';
  import type { CommandInfo, CommandOutput, CommandRun, WorkstationView } from '../lib/protocol';
  import { push } from '../lib/push.svelte';
  import { ApiError, hub } from '../lib/hub.svelte';

  let { ws }: { ws: WorkstationView } = $props();

  let names = $state<CommandInfo[] | null>(null);
  /** Values typed for the chosen command's {{parameters}}. */
  let args = $state<Record<string, string>>({});
  const chosen = $derived(names?.find((c) => c.name === confirm));
  const missing = $derived((chosen?.params ?? []).some((p) => !(args[p] ?? '').trim()));
  function choose(name: string) {
    confirm = name;
    args = {};
  }
  let error = $state<string | null>(null);
  let confirm = $state<string | null>(null);
  let running = $state<string | null>(null);
  let result = $state<{ name: string; output: CommandOutput } | null>(null);
  let runs = $state<CommandRun[]>([]);
  let notice = $state<string | null>(null);

  const base = $derived(`/api/workstations/${encodeURIComponent(ws.info.id)}/commands`);

  onMount(() => {
    (async () => {
      try {
        // Older hubs ignore `detail` and answer plain names.
        const list = await hub.api<(CommandInfo | string)[]>(`${base}?detail=1`);
        names = list.map((c) => (typeof c === 'string' ? { name: c, params: [] } : c));
      } catch (e) {
        error = e instanceof ApiError ? e.message : 'Couldn’t load commands.';
      }
    })();
    loadRuns();
    // Keep "running…" rows fresh while this panel is open.
    const timer = setInterval(() => {
      if (document.visibilityState === 'visible' && runs.some((r) => r.finished_ms == null && !r.lost)) loadRuns();
    }, 5000);
    return () => clearInterval(timer);
  });

  async function loadRuns() {
    try {
      runs = await hub.api<CommandRun[]>(`${base}/runs`);
    } catch {
      // Older hubs don't have background runs; just show none.
    }
  }

  async function start(name: string) {
    confirm = null;
    error = null;
    notice = null;
    try {
      const run = await hub.api<CommandRun>(`${base}/start`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ name, args }),
      });
      runs = [run, ...runs.filter((r) => r.id !== run.id)];
      notice =
        push.state === 'on'
          ? `Started “${name}”. You’ll get a notification when it’s done.`
          : `Started “${name}”. Turn on notifications in Settings to hear when it’s done.`;
    } catch (e) {
      error = e instanceof ApiError ? e.message : `Couldn’t start ${name}.`;
    }
  }

  function runStatus(r: CommandRun): { text: string; bad: boolean } {
    if (r.lost) return { text: 'no answer from the workstation', bad: true };
    if (!r.output) return { text: 'running…', bad: false };
    if (r.output.timed_out) return { text: 'stopped after a day', bad: true };
    if (r.output.exit_code === 0) return { text: 'finished', bad: false };
    return { text: r.output.exit_code == null ? 'didn’t run' : `exit code ${r.output.exit_code}`, bad: true };
  }

  function took(r: CommandRun): string {
    const end = r.finished_ms ?? hub.now;
    const s = Math.max(0, Math.round((end - r.started_ms) / 1000));
    return s < 60 ? `${s} s` : s < 3600 ? `${Math.floor(s / 60)} min` : `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min`;
  }

  let openRun = $state<number | null>(null);

  async function run(name: string) {
    confirm = null;
    running = name;
    result = null;
    error = null;
    try {
      const output = await hub.api<CommandOutput>(`${base}/run`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ name, args }),
      });
      result = { name, output };
    } catch (e) {
      error = e instanceof ApiError ? e.message : `Couldn’t run ${name}.`;
    } finally {
      running = null;
    }
  }
</script>

<section class="panel">
  <h2>Quick commands</h2>
  {#if error}<p class="error">{error}</p>{/if}
  {#if names === null && !error}
    <p class="muted">Loading…</p>
  {:else if names && names.length === 0}
    <p class="muted">No commands saved yet. Add some on {ws.info.name}'s settings page (tray icon → Open settings).</p>
  {:else if names}
    {#if !ws.capabilities.commands.write}
      <p class="muted">Running commands is turned off on {ws.info.name}; you can only see them.</p>
    {/if}
    <div class="grid">
      {#each names as c (c.name)}
        <button disabled={running !== null || !ws.capabilities.commands.write} onclick={() => choose(c.name)}>
          {running === c.name ? 'Running…' : c.name}{c.params.length ? '…' : ''}
        </button>
      {/each}
    </div>
  {/if}

  {#if confirm}
    <div class="confirm">
      <span>Run “{confirm}” on {ws.info.name}?</span>
      {#each chosen?.params ?? [] as p (p)}
        <label class="param">
          <span>{p}</span>
          <input
            bind:value={args[p]}
            autocapitalize="off"
            autocorrect="off"
            spellcheck="false"
            maxlength="200"
            placeholder="letters, digits, spaces, . _ - / : @ + , ="
          />
        </label>
      {/each}
      <button class="primary" disabled={missing} onclick={() => run(confirm!)}>Run</button>
      <button disabled={missing} onclick={() => start(confirm!)} title="No time limit; get a notification when it ends">In background</button>
      <button onclick={() => (confirm = null)}>Cancel</button>
    </div>
  {/if}
  {#if notice}<p class="ok">{notice}</p>{/if}

  {#if result}
    <div class="result">
      <div class="status" class:bad={result.output.timed_out || (result.output.exit_code ?? 0) !== 0}>
        {result.name}:
        {result.output.timed_out
          ? 'stopped after 2 minutes'
          : result.output.exit_code === 0
            ? 'finished'
            : `exited with code ${result.output.exit_code ?? '?'}`}
      </div>
      {#if result.output.output.trim()}<pre>{result.output.output}</pre>{/if}
    </div>
  {/if}

  {#if runs.length}
    <div class="runs">
      <h3>Background runs</h3>
      {#each runs.slice(0, 8) as r (r.id)}
        {@const st = runStatus(r)}
        <button class="run" onclick={() => (openRun = openRun === r.id ? null : r.id)} aria-expanded={openRun === r.id}>
          <span class="name">{r.name}</span>
          <span class="st" class:bad={st.bad} class:live={!r.output && !r.lost}>{st.text}</span>
          <span class="muted">{took(r)}</span>
        </button>
        {#if openRun === r.id && r.output?.output.trim()}<pre>{r.output.output}</pre>{/if}
      {/each}
    </div>
  {/if}
</section>

<style>
  .param {
    display: grid;
    gap: 4px;
    width: 100%;
    font-size: 13px;
    color: var(--muted);
  }
  .param input {
    font: inherit;
    font-size: 16px;
    color: var(--text);
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    padding: 8px 10px;
  }
  .ok {
    color: var(--ok);
    font-size: 14px;
    margin: 0;
  }
  .runs {
    display: grid;
    gap: 4px;
  }
  .runs h3 {
    font-size: 12px;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--muted);
    margin: 4px 0 2px;
    font-weight: 600;
  }
  .run {
    display: grid;
    grid-template-columns: 1fr auto auto;
    gap: 10px;
    align-items: center;
    text-align: left;
    padding: 8px 10px;
  }
  .run .name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .run .st {
    font-size: 13px;
    color: var(--ok);
  }
  .run .st.bad {
    color: var(--bad);
  }
  .run .st.live {
    color: var(--accent);
  }
  .run .muted {
    font-size: 13px;
  }
  .panel {
    background: var(--glass);
    border: 1px solid var(--line);
    border-radius: var(--r-lg);
    padding: 14px 16px;
    margin-bottom: 12px;
    display: grid;
    gap: 10px;
  }
  h2 {
    font-size: 13px;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--muted);
    margin: 0;
    font-weight: 600;
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(140px, 1fr));
    gap: 8px;
  }
  button {
    font: inherit;
    font-size: 15px;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 11px 8px;
  }
  button:disabled {
    opacity: 0.6;
  }
  .confirm {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
    align-items: center;
    font-size: 14px;
  }
  .confirm span {
    flex-basis: 100%;
  }
  .confirm button {
    padding: 8px 14px;
  }
  .confirm .primary {
    background: var(--accent);
    border-color: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
    font-weight: 600;
  }
  .status {
    font-size: 14px;
    color: var(--ok);
  }
  .status.bad {
    color: var(--bad);
  }
  pre {
    margin: 6px 0 0;
    max-height: 260px;
    overflow: auto;
    background: #0b0d11;
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    padding: 8px 10px;
    font-size: 12px;
    white-space: pre-wrap;
    word-break: break-word;
  }
  .muted {
    color: var(--muted);
    font-size: 14px;
    margin: 0;
  }
  .error {
    color: var(--bad);
    font-size: 14px;
    margin: 0;
  }
</style>
