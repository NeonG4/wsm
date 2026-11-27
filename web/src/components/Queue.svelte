<script lang="ts">
  import { onMount } from 'svelte';
  import type {
    ClaudeSession,
    Control,
    LaunchableApp,
    ProcessInfo,
    QueueAction,
    QueueItem,
    Trigger,
    WorkstationView,
  } from '../lib/protocol';
  import { ApiError, hub } from '../lib/hub.svelte';
  import { ago } from '../lib/format';
  import { describeNext } from '../lib/schedules.svelte';

  let { ws, hubOnline, now }: { ws: WorkstationView; hubOnline: boolean; now: number } = $props();

  const caps = $derived(ws.capabilities);
  const online = $derived(ws.presence === 'online');
  const base = $derived(`/api/workstations/${encodeURIComponent(ws.info.id)}`);

  let items = $state<QueueItem[]>([]);
  let sessions = $state<ClaudeSession[]>([]);
  let error = $state<string | null>(null);
  let confirmDelete = $state<string | null>(null);

  const mine = $derived(items.filter((i) => i.workstation_id === ws.info.id));

  async function load() {
    try {
      items = await hub.api<QueueItem[]>('/api/queue');
    } catch {
      // Keep what's shown.
    }
    if (caps.claude_code.read) {
      try {
        sessions = await hub.api<ClaudeSession[]>(`${base}/claude`);
      } catch {
        sessions = [];
      }
    }
  }

  onMount(() => {
    load();
    const timer = setInterval(() => document.visibilityState === 'visible' && load(), 5000);
    return () => clearInterval(timer);
  });

  const folder = (cwd: string) => cwd.replace(/[\\/]+$/, '').split(/[\\/]/).pop() || cwd;

  /** The item's label, with a time in the phone's own words. */
  function label(i: QueueItem) {
    if (i.trigger.type !== 'at') return i.label;
    const at = describeNext(i.trigger.at_ms, now);
    return i.label.replace(/^At a set time/, at.charAt(0).toUpperCase() + at.slice(1));
  }

  function status(i: QueueItem) {
    if (i.done) return `Done ${i.last_fired_ms ? ago(i.last_fired_ms, now) : ''}`;
    if (i.repeat) return i.fired_count ? `Every time · ${i.fired_count}× so far` : 'Every time';
    return 'Waiting';
  }

  async function remove(i: QueueItem) {
    try {
      await hub.api(`/api/queue/${encodeURIComponent(i.id)}`, { method: 'DELETE' });
      items = items.filter((x) => x.id !== i.id);
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t remove it.';
    } finally {
      confirmDelete = null;
    }
  }

  // --- The "add to queue" sheet ------------------------------------------------------------

  type When = 'claude' | 'process' | 'time';
  const whens = $derived(
    (
      [
        ['claude', 'Claude finishes', caps.claude_code.read],
        ['process', 'A process ends', caps.processes.read && online],
        ['time', 'At a time', true],
      ] as const
    ).filter(([, , ok]) => ok),
  );

  let open = $state(false);
  let when = $state<When>('time');
  let claudeFolder = $state('');
  let repeat = $state(false);
  let processes = $state<ProcessInfo[]>([]);
  let processFilter = $state('');
  let pid = $state<number | null>(null);
  let date = $state('');
  let time = $state('');
  let apps = $state<LaunchableApp[]>([]);
  let commands = $state<string[]>([]);
  type Step = { key: string; text: string };
  let steps = $state<Step[]>([{ key: 'notify', text: '' }]);
  let saving = $state(false);
  let sheetError = $state<string | null>(null);

  // What can be done here, by the workstation's switches.
  const controls: [string, string, Control, boolean][] = $derived([
    ['lock', 'Lock', { action: 'lock' }, caps.quick_controls.write],
    ['display_off', 'Turn the display off', { action: 'display_off' }, caps.quick_controls.write],
    ['play_pause', 'Play / pause media', { action: 'media_play_pause' }, caps.media.write],
    ['mute', 'Mute / unmute', { action: 'toggle_mute' }, caps.media.write],
    ['sleep', 'Sleep', { action: 'sleep' }, caps.power.write],
    ['hibernate', 'Hibernate', { action: 'hibernate' }, caps.power.write && ws.info.os !== 'macos'],
    ['sign_out', 'Sign out', { action: 'sign_out' }, caps.power.write],
    ['restart', 'Restart', { action: 'restart', delay_secs: 0 }, caps.power.write],
    ['shutdown', 'Shut down', { action: 'shutdown', delay_secs: 0 }, caps.power.write],
  ]);
  const choices = $derived([
    { key: 'notify', label: 'Notify my phone' },
    ...apps.map((a) => ({ key: `app:${a.id}`, label: `Open ${a.name}` })),
    ...commands.map((c) => ({ key: `cmd:${c}`, label: `Run “${c}”` })),
    ...controls.filter(([, , , ok]) => ok).map(([k, l]) => ({ key: `ctl:${k}`, label: l })),
  ]);

  const shownProcesses = $derived.by(() => {
    const f = processFilter.trim().toLowerCase();
    const list = f ? processes.filter((p) => p.name.toLowerCase().includes(f) || String(p.pid) === f) : processes;
    return list.slice(0, 60);
  });

  function pad(n: number) {
    return String(n).padStart(2, '0');
  }

  export function start(preset?: { claudeFolder?: string }) {
    const soon = new Date(Date.now() + 30 * 60_000);
    date = `${soon.getFullYear()}-${pad(soon.getMonth() + 1)}-${pad(soon.getDate())}`;
    time = `${pad(soon.getHours())}:${pad(soon.getMinutes())}`;
    when = preset?.claudeFolder !== undefined ? 'claude' : (whens[0]?.[0] ?? 'time');
    claudeFolder = preset?.claudeFolder ?? '';
    repeat = false;
    pid = null;
    processFilter = '';
    steps = [{ key: 'notify', text: '' }];
    sheetError = null;
    open = true;
    // What there is to pick from (best effort; the lists just stay short if it fails).
    if (online && caps.processes.read) {
      hub
        .api<ProcessInfo[]>(`${base}/processes`)
        .then((p) => (processes = [...p].sort((a, b) => a.name.localeCompare(b.name) || a.pid - b.pid)))
        .catch(() => {});
    }
    if (online && caps.launch_apps.read && caps.launch_apps.write && !apps.length) {
      hub.api<LaunchableApp[]>(`${base}/apps`).then((a) => (apps = a)).catch(() => {});
    }
    if (online && caps.commands.read && caps.commands.write && !commands.length) {
      hub.api<string[]>(`${base}/commands`).then((c) => (commands = c)).catch(() => {});
    }
  }

  function action(step: Step): QueueAction | null {
    if (step.key === 'notify') return { type: 'notify', text: step.text.trim() };
    if (step.key.startsWith('app:')) {
      const app = apps.find((a) => `app:${a.id}` === step.key);
      return app ? { type: 'open_app', app_id: app.id, name: app.name } : null;
    }
    if (step.key.startsWith('cmd:')) return { type: 'run_command', name: step.key.slice(4) };
    const c = controls.find(([k]) => `ctl:${k}` === step.key);
    return c ? { type: 'control', control: c[2] } : null;
  }

  async function save() {
    let trigger: Trigger;
    if (when === 'claude') {
      trigger = { type: 'claude_done', folder: claudeFolder.trim() };
    } else if (when === 'process') {
      const p = processes.find((x) => x.pid === pid);
      if (!p) {
        sheetError = 'Pick the process to wait for.';
        return;
      }
      trigger = { type: 'process_exit', pid: p.pid, name: p.name };
    } else {
      const at = new Date(`${date}T${time}`).getTime();
      if (!Number.isFinite(at) || at <= Date.now()) {
        sheetError = 'Pick a time in the future.';
        return;
      }
      trigger = { type: 'at', at_ms: at };
    }
    const actions = steps.map(action).filter((a): a is QueueAction => a !== null);
    if (!actions.length) {
      sheetError = 'Add something to do.';
      return;
    }
    saving = true;
    sheetError = null;
    try {
      // Face ID first for risky actions, when it's set up (the hub answers 428).
      const item = await hub.api<QueueItem>('/api/queue', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ workstation_id: ws.info.id, trigger, actions, repeat: when === 'claude' && repeat }),
      });
      items = [item, ...items];
      open = false;
    } catch (e) {
      sheetError = e instanceof ApiError ? e.message : 'Couldn’t add it.';
    } finally {
      saving = false;
    }
  }
</script>

{#if caps.claude_code.read}
  <section class="panel">
    <div class="head"><h2>Claude Code</h2></div>
    {#if !sessions.length}
      <p class="muted">
        No sessions yet. Connect Claude Code on this workstation’s settings page, then start a prompt: it shows up here.
      </p>
    {/if}
    {#each sessions.slice(0, 5) as s (s.session_id)}
      <div class="session">
        <div class="text">
          <strong>{folder(s.cwd)}</strong>
          <span class="muted">
            {#if s.state === 'working'}<span class="dot working"></span>Working · started {ago(s.updated_ms, now)}
            {:else}<span class="dot"></span>Finished {ago(s.updated_ms, now)}{/if}
          </span>
          {#if s.state === 'done' && s.last_message}<span class="said">“{s.last_message}”</span>{/if}
        </div>
        {#if hubOnline}
          <button class="small" onclick={() => start({ claudeFolder: folder(s.cwd) })}>When done…</button>
        {/if}
      </div>
    {/each}
  </section>
{/if}

<section class="panel">
  <div class="head">
    <h2>Queue</h2>
    {#if hubOnline}<button class="small" onclick={() => start()}>Add</button>{/if}
  </div>
  {#if error}<p class="error">{error}</p>{/if}
  {#if !mine.length}
    <p class="muted">
      Nothing queued. Get a notification when Claude finishes, open the Clock when a terminal closes, lock it at a set
      time…
    </p>
  {/if}
  {#each mine as i (i.id)}
    <div class="item" class:off={i.done}>
      <div class="text">
        <strong>{label(i)}</strong>
        <span class="muted">{status(i)}{i.by_claude ? ' · set up by Claude' : ''}</span>
        {#if i.last_result}<span class="last" class:bad={i.last_ok === false}>{i.last_result}</span>{/if}
      </div>
      {#if confirmDelete === i.id}
        <button class="danger" onclick={() => remove(i)}>Remove</button>
      {:else}
        <button class="icon" onclick={() => (confirmDelete = i.id)} aria-label="Remove {label(i)}">✕</button>
      {/if}
    </div>
  {/each}
</section>

{#if open}
  <div class="sheet-backdrop" role="presentation" onclick={() => (open = false)}></div>
  <div class="sheet" role="dialog" aria-modal="true" aria-label="Add to the queue for {ws.info.name}">
    <h3>Queue on {ws.info.name}</h3>
    <span class="caption">When</span>
    <div class="seg" style="grid-template-columns: repeat({whens.length}, 1fr)" role="radiogroup" aria-label="When">
      {#each whens as [id, text] (id)}
        <button role="radio" aria-checked={when === id} class:on={when === id} onclick={() => (when = id)}>{text}</button>
      {/each}
    </div>

    {#if when === 'claude'}
      <label class="field">
        <span>In folder (empty: any session)</span>
        <input bind:value={claudeFolder} list="claude-folders" placeholder="any session" autocapitalize="off" />
        <datalist id="claude-folders">
          {#each [...new Set(sessions.map((s) => folder(s.cwd)))] as f (f)}<option value={f}></option>{/each}
        </datalist>
      </label>
      <label class="check">
        <input type="checkbox" bind:checked={repeat} />
        <span>Every time (keep it in the queue)</span>
      </label>
    {:else if when === 'process'}
      <label class="field">
        <span>Process</span>
        <input bind:value={processFilter} placeholder="Search, e.g. pwsh" autocapitalize="off" />
      </label>
      <div class="pick" role="listbox" aria-label="Processes">
        {#if !processes.length}<p class="muted">Loading processes…</p>{/if}
        {#each shownProcesses as p (p.pid)}
          <button role="option" aria-selected={pid === p.pid} class:on={pid === p.pid} onclick={() => (pid = p.pid)}>
            <span>{p.name}</span><span class="muted">PID {p.pid}</span>
          </button>
        {/each}
      </div>
    {:else}
      <div class="row">
        <label class="field"><span>On</span><input type="date" bind:value={date} required /></label>
        <label class="field"><span>At</span><input type="time" bind:value={time} required /></label>
      </div>
    {/if}

    <span class="caption">Then</span>
    {#each steps as step, n (n)}
      <div class="step">
        <select bind:value={step.key} aria-label="Step {n + 1}">
          {#each choices as c (c.key)}<option value={c.key}>{c.label}</option>{/each}
        </select>
        {#if steps.length > 1}
          <button class="icon" onclick={() => (steps = steps.filter((_, k) => k !== n))} aria-label="Remove step {n + 1}">✕</button>
        {/if}
      </div>
      {#if step.key === 'notify'}
        <input class="indent" bind:value={step.text} maxlength="200" placeholder="Message (optional: says what happened)" />
      {/if}
    {/each}
    {#if steps.length < 4}
      <button class="link" onclick={() => (steps = [...steps, { key: choices[1]?.key ?? 'notify', text: '' }])}>
        + And then…
      </button>
    {/if}

    {#if sheetError}<p class="error">{sheetError}</p>{/if}
    <div class="actions">
      <button onclick={() => (open = false)}>Cancel</button>
      <button class="primary" disabled={saving} onclick={save}>{saving ? 'Adding…' : 'Add to queue'}</button>
    </div>
  </div>
{/if}

<style>
  .panel {
    background: var(--glass);
    border: 1px solid var(--line);
    border-radius: var(--r-lg);
    padding: 14px 16px;
    margin-bottom: 12px;
    display: grid;
    gap: 10px;
  }
  .head {
    display: flex;
    justify-content: space-between;
    align-items: center;
  }
  h2 {
    font-size: 13px;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--muted);
    margin: 0;
    font-weight: 600;
  }
  h3 {
    margin: 0 0 4px;
    font-size: 17px;
  }
  button,
  select,
  input {
    font: inherit;
    font-size: 16px;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 9px 12px;
  }
  input,
  select {
    background: var(--bg);
    width: 100%;
    box-sizing: border-box;
  }
  button.small {
    padding: 5px 12px;
    font-size: 14px;
    flex-shrink: 0;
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
  .item,
  .session {
    display: grid;
    grid-template-columns: 1fr auto;
    gap: 10px;
    align-items: center;
    padding-top: 10px;
    border-top: 1px solid var(--border);
  }
  .item.off .text {
    opacity: 0.55;
  }
  .text {
    display: grid;
    gap: 2px;
    min-width: 0;
  }
  .text strong {
    overflow-wrap: anywhere;
  }
  .text .muted {
    font-size: 13px;
  }
  .said {
    font-size: 13px;
    color: var(--muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .dot {
    display: inline-block;
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: var(--ok);
    margin-right: 6px;
    vertical-align: 1px;
  }
  .dot.working {
    background: var(--accent);
    animation: pulse 1.4s infinite ease-in-out;
  }
  @keyframes pulse {
    50% {
      opacity: 0.3;
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .dot.working {
      animation: none;
    }
  }
  .last {
    font-size: 12px;
    color: var(--ok);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .last.bad {
    color: var(--bad);
  }
  .icon {
    background: none;
    border: 0;
    color: var(--muted);
    padding: 6px 8px;
  }
  .danger {
    color: var(--bad);
    font-size: 14px;
    padding: 6px 10px;
  }
  .sheet-backdrop {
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
    gap: 10px;
    max-height: 90vh;
    overflow-y: auto;
  }
  .caption,
  .field span {
    font-size: 13px;
    color: var(--muted);
  }
  .field {
    display: grid;
    gap: 4px;
  }
  .row {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 10px;
  }
  .seg {
    display: grid;
    gap: 4px;
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 3px;
  }
  .seg button {
    border: 0;
    background: none;
    color: var(--muted);
    padding: 7px 4px;
    font-size: 14px;
  }
  .seg button.on,
  .pick button.on {
    background: var(--accent-soft);
    color: var(--accent);
    border-color: var(--accent);
  }
  .check {
    display: flex;
    gap: 10px;
    align-items: center;
    font-size: 15px;
  }
  .check input {
    width: 20px;
    height: 20px;
    padding: 0;
  }
  .pick {
    display: grid;
    gap: 4px;
    max-height: 220px;
    overflow-y: auto;
  }
  .pick button {
    display: flex;
    justify-content: space-between;
    gap: 8px;
    text-align: left;
    padding: 8px 12px;
  }
  .pick button span:first-child {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .step {
    display: grid;
    grid-template-columns: 1fr auto;
    gap: 6px;
    align-items: center;
  }
  .indent {
    font-size: 15px;
  }
  .link {
    background: none;
    border: 0;
    color: var(--accent);
    padding: 4px 0;
    text-align: left;
    font-size: 15px;
  }
  .actions {
    display: flex;
    gap: 10px;
    margin-top: 4px;
  }
  .actions button {
    flex: 1;
  }
  .primary {
    background: var(--accent);
    border-color: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
    font-weight: 600;
  }
</style>
