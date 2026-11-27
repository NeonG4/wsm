<script lang="ts">
  import { onMount } from 'svelte';
  import type { Control, NotifyWhen, Schedule, ScheduledAction, WorkstationView } from '../lib/protocol';
  import { ApiError, hub } from '../lib/hub.svelte';
  import { DAY_NAMES, describeNext, describeWhen, localZone, schedules } from '../lib/schedules.svelte';

  let { ws, hubOnline }: { ws: WorkstationView; hubOnline: boolean } = $props();

  const caps = $derived(ws.capabilities);
  const list = $derived(schedules.forWorkstation(ws.info.id));
  const canWake = $derived(!ws.info.is_primary && (ws.info.mac_addresses?.length ?? 0) > 0);

  let commands = $state<string[]>([]);
  let error = $state<string | null>(null);
  let confirmDelete = $state<string | null>(null);

  onMount(() => {
    schedules.load();
    if (caps.commands.read && caps.commands.write && ws.presence === 'online') {
      hub
        .api<string[]>(`/api/workstations/${encodeURIComponent(ws.info.id)}/commands`)
        .then((c) => (commands = c))
        .catch(() => {});
    }
  });

  // What can be scheduled here, by the workstation's switches.
  type Option = { key: string; label: string; action: ScheduledAction };
  const control = (c: Control): ScheduledAction => ({ type: 'control', control: c });
  const options = $derived.by(() => {
    const o: Option[] = [];
    if (caps.quick_controls.write) {
      o.push({ key: 'lock', label: 'Lock', action: control({ action: 'lock' }) });
      o.push({ key: 'display_off', label: 'Turn the display off', action: control({ action: 'display_off' }) });
    }
    if (caps.media.write) {
      o.push({ key: 'pause', label: 'Play / pause media', action: control({ action: 'media_play_pause' }) });
      o.push({ key: 'mute', label: 'Mute / unmute', action: control({ action: 'toggle_mute' }) });
    }
    if (caps.power.write) {
      o.push({ key: 'sleep', label: 'Sleep', action: control({ action: 'sleep' }) });
      if (ws.info.os !== 'macos') o.push({ key: 'hibernate', label: 'Hibernate', action: control({ action: 'hibernate' }) });
      o.push({ key: 'sign_out', label: 'Sign out', action: control({ action: 'sign_out' }) });
      o.push({ key: 'restart', label: 'Restart', action: control({ action: 'restart', delay_secs: 0 }) });
      o.push({ key: 'shutdown', label: 'Shut down', action: control({ action: 'shutdown', delay_secs: 0 }) });
    }
    for (const name of commands) o.push({ key: `cmd:${name}`, label: `Run “${name}”`, action: { type: 'run_command', name } });
    if (canWake) o.push({ key: 'wake', label: 'Wake (Wake-on-LAN)', action: { type: 'wake' } });
    return o;
  });

  // New-schedule sheet
  let open = $state(false);
  let choice = $state('');
  let label = $state('');
  let repeat = $state(true);
  let time = $state('23:00');
  let date = $state('');
  let days = $state<number[]>([0, 1, 2, 3, 4]);
  let notify = $state<NotifyWhen>('on_failure');
  let saving = $state(false);

  function pad(n: number) {
    return String(n).padStart(2, '0');
  }

  export function start(preset?: string) {
    const soon = new Date(Date.now() + 60 * 60_000);
    choice = preset ?? options[0]?.key ?? '';
    label = '';
    repeat = true;
    time = `${pad(soon.getHours())}:00`;
    date = `${soon.getFullYear()}-${pad(soon.getMonth() + 1)}-${pad(soon.getDate())}`;
    days = [0, 1, 2, 3, 4];
    notify = 'on_failure';
    error = null;
    open = true;
  }

  function toggleDay(d: number) {
    days = days.includes(d) ? days.filter((x) => x !== d) : [...days, d].sort();
  }

  async function save() {
    const opt = options.find((o) => o.key === choice);
    if (!opt) return;
    const [h, m] = time.split(':').map(Number);
    let when: Schedule['when'];
    if (repeat) {
      if (!days.length) {
        error = 'Pick at least one day.';
        return;
      }
      when = { type: 'weekly', days, minute_of_day: h * 60 + m, tz: localZone() };
    } else {
      const at = new Date(`${date}T${time}`).getTime();
      if (!Number.isFinite(at) || at <= Date.now()) {
        error = 'Pick a time in the future.';
        return;
      }
      when = { type: 'once', at_ms: at };
    }
    saving = true;
    error = null;
    try {
      await schedules.create({ workstation_id: ws.info.id, label: label.trim() || undefined, action: opt.action, when, notify });
      open = false;
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t save the schedule.';
    } finally {
      saving = false;
    }
  }

  async function toggle(s: Schedule) {
    error = null;
    try {
      await schedules.setEnabled(s.id, !s.enabled);
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t change it.';
    }
  }

  async function remove(s: Schedule) {
    try {
      await schedules.remove(s.id);
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t delete it.';
    } finally {
      confirmDelete = null;
    }
  }
</script>

{#if options.length || list.length}
  <section class="panel">
    <div class="head">
      <h2>Schedules</h2>
      {#if options.length && hubOnline}<button class="add" onclick={() => start()}>New</button>{/if}
    </div>
    {#if error && !open}<p class="error">{error}</p>{/if}
    {#if !list.length}
      <p class="muted">Nothing scheduled. Lock it every night, shut it down at a set time, run a command each morning…</p>
    {/if}
    {#each list as s (s.id)}
      <div class="item" class:off={!s.enabled}>
        <div class="text">
          <strong>{s.label}</strong>
          <span class="muted">
            {describeWhen(s.when)}{#if s.enabled && s.next_run_ms && s.when.type === 'weekly'} · next {describeNext(s.next_run_ms, hub.now)}{/if}
            {#if !s.enabled && s.when.type === 'once' && s.last_run_ms} · done{/if}
          </span>
          {#if s.last_result}
            <span class="last" class:bad={s.last_ok === false}>{s.last_result}</span>
          {/if}
        </div>
        <label class="switch" aria-label="{s.enabled ? 'Turn off' : 'Turn on'} {s.label}">
          <input type="checkbox" checked={s.enabled} onchange={() => toggle(s)} disabled={!hubOnline} />
          <span></span>
        </label>
        {#if confirmDelete === s.id}
          <button class="danger" onclick={() => remove(s)}>Delete</button>
        {:else}
          <button class="icon" onclick={() => (confirmDelete = s.id)} aria-label="Delete {s.label}">✕</button>
        {/if}
      </div>
    {/each}
  </section>
{/if}

{#if open}
  <div class="sheet-backdrop" role="presentation" onclick={() => (open = false)}></div>
  <div class="sheet" role="dialog" aria-modal="true" aria-label="New schedule for {ws.info.name}">
    <h3>New schedule for {ws.info.name}</h3>
    <label class="field">
      <span>Do</span>
      <select bind:value={choice}>
        {#each options as o (o.key)}<option value={o.key}>{o.label}</option>{/each}
      </select>
    </label>
    <div class="seg" role="radiogroup" aria-label="How often">
      <button role="radio" aria-checked={repeat} class:on={repeat} onclick={() => (repeat = true)}>Repeat</button>
      <button role="radio" aria-checked={!repeat} class:on={!repeat} onclick={() => (repeat = false)}>Once</button>
    </div>
    {#if repeat}
      <div class="days" role="group" aria-label="Days">
        {#each DAY_NAMES as name, i (name)}
          <button class:on={days.includes(i)} aria-pressed={days.includes(i)} onclick={() => toggleDay(i)}>{name.slice(0, 2)}</button>
        {/each}
      </div>
      <label class="field"><span>At</span><input type="time" bind:value={time} required /></label>
    {:else}
      <div class="row">
        <label class="field"><span>On</span><input type="date" bind:value={date} required /></label>
        <label class="field"><span>At</span><input type="time" bind:value={time} required /></label>
      </div>
    {/if}
    <label class="field">
      <span>Notify me</span>
      <select bind:value={notify}>
        <option value="on_failure">If it doesn't work</option>
        <option value="always">Every time</option>
        <option value="never">Never</option>
      </select>
    </label>
    <label class="field">
      <span>Name (optional)</span>
      <input bind:value={label} maxlength="60" placeholder={options.find((o) => o.key === choice)?.label ?? ''} />
    </label>
    {#if error}<p class="error">{error}</p>{/if}
    <div class="actions">
      <button onclick={() => (open = false)}>Cancel</button>
      <button class="primary" disabled={saving || !choice} onclick={save}>{saving ? 'Saving…' : 'Save'}</button>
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
    margin: 0 0 12px;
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
  button.add {
    padding: 5px 12px;
    font-size: 14px;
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
  .item {
    display: grid;
    grid-template-columns: 1fr auto auto;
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
  .text .muted {
    font-size: 13px;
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
  .switch {
    position: relative;
    width: 44px;
    height: 26px;
  }
  .switch input {
    opacity: 0;
    position: absolute;
    inset: 0;
    margin: 0;
    width: 100%;
    height: 100%;
    z-index: 1;
    cursor: pointer;
  }
  .switch span {
    position: absolute;
    inset: 0;
    border-radius: 13px;
    background: var(--border);
    transition: background 0.15s;
  }
  .switch span::after {
    content: '';
    position: absolute;
    top: 3px;
    left: 3px;
    width: 20px;
    height: 20px;
    border-radius: 50%;
    background: #fff;
    transition: transform 0.15s;
  }
  .switch input:checked + span {
    background: var(--ok);
  }
  .switch input:checked + span::after {
    transform: translateX(18px);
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
    gap: 12px;
    max-height: 90vh;
    overflow-y: auto;
  }
  .field {
    display: grid;
    gap: 4px;
  }
  .field span {
    font-size: 13px;
    color: var(--muted);
  }
  .row {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 10px;
  }
  .seg {
    display: grid;
    grid-template-columns: 1fr 1fr;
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
    padding: 7px;
  }
  .seg button.on,
  .days button.on {
    background: var(--accent-soft);
    color: var(--accent);
    border-color: var(--accent);
  }
  .days {
    display: grid;
    grid-template-columns: repeat(7, 1fr);
    gap: 4px;
  }
  .days button {
    padding: 8px 0;
    font-size: 14px;
  }
  .actions {
    display: flex;
    gap: 10px;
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
