<script lang="ts">
  import { any, type Control, type WorkstationView } from '../lib/protocol';
  import { ApiError, hub } from '../lib/hub.svelte';
  import AppLauncher from './AppLauncher.svelte';
  import Clipboard from './Clipboard.svelte';
  import QuickCommands from './QuickCommands.svelte';
  import Schedules from './Schedules.svelte';
  import { nextAt, schedules } from '../lib/schedules.svelte';

  let { ws, hubOnline }: { ws: WorkstationView; hubOnline: boolean } = $props();

  type PowerAction = 'shutdown' | 'restart' | 'sleep' | 'hibernate' | 'sign_out';
  const DELAYS = [
    [0, 'Now'],
    [60, '1 min'],
    [300, '5 min'],
    [900, '15 min'],
    [1800, '30 min'],
    [3600, '1 hour'],
    [-1, 'At…'],
  ] as const;
  /** `delay` value meaning "at a clock time" (a one-off schedule). */
  const AT_TIME = -1;
  let atTime = $state('23:00');
  const LABELS: Record<PowerAction, string> = {
    shutdown: 'Shut down',
    restart: 'Restart',
    sleep: 'Sleep',
    hibernate: 'Hibernate',
    sign_out: 'Sign out',
  };

  let busy = $state<string | null>(null);
  let notice = $state<{ text: string; error: boolean } | null>(null);
  let confirm = $state<PowerAction | null>(null);
  let delay = $state(0);
  let url = $state('');
  let message = $state('');

  const online = $derived(hubOnline && ws.presence === 'online');
  const caps = $derived(ws.capabilities);
  const pending = $derived(ws.pending_power);
  const isMac = $derived(ws.info.os === 'macos');

  async function send(control: Control, done: string) {
    busy = control.action;
    notice = null;
    try {
      await hub.api(`/api/workstations/${encodeURIComponent(ws.info.id)}/control`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(control),
      });
      notice = { text: done, error: false };
      return true;
    } catch (e) {
      notice = { text: e instanceof ApiError ? e.message : 'That didn’t work.', error: true };
      return false;
    } finally {
      busy = null;
    }
  }

  async function confirmPower() {
    if (!confirm) return;
    const action = confirm;
    const name = ws.info.name;
    let control: Control;
    let done: string;
    if ((action === 'shutdown' || action === 'restart') && delay === AT_TIME) {
      const at = nextAt(atTime);
      busy = action;
      notice = null;
      try {
        await schedules.create({
          workstation_id: ws.info.id,
          action: { type: 'control', control: { action, delay_secs: 0 } },
          when: { type: 'once', at_ms: at },
          notify: 'on_failure',
        });
        const t = new Date(at).toLocaleString([], { weekday: 'short', hour: 'numeric', minute: '2-digit' });
        notice = { text: `${name} will ${action === 'shutdown' ? 'shut down' : 'restart'} ${t}. It’s under Schedules.`, error: false };
        confirm = null;
      } catch (e) {
        notice = { text: e instanceof ApiError ? e.message : 'Couldn’t schedule that.', error: true };
      } finally {
        busy = null;
      }
      return;
    }
    if (action === 'shutdown' || action === 'restart') {
      control = { action, delay_secs: delay };
      const when = DELAYS.find(([s]) => s === delay)?.[1];
      done =
        action === 'shutdown'
          ? delay === 0 ? `${name} is shutting down.` : `${name} will shut down in ${when}.`
          : delay === 0 ? `${name} is restarting.` : `${name} will restart in ${when}.`;
    } else {
      control = { action };
      done = { sleep: `${name} is going to sleep.`, hibernate: `${name} is hibernating.`, sign_out: `Signing out of ${name}.` }[action];
    }
    if (await send(control, done)) confirm = null;
  }

  function openConfirm(action: PowerAction) {
    confirm = action;
    delay = 0;
    notice = null;
  }

  function when(ms: number) {
    const d = new Date(ms);
    const mins = Math.max(0, Math.round((ms - hub.now) / 60000));
    const time = d.toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
    return mins < 1 ? `at ${time} (under a minute)` : `at ${time} (in ${mins} min)`;
  }

  async function openUrl(e: SubmitEvent) {
    e.preventDefault();
    let target = url.trim();
    if (!/^https?:\/\//i.test(target)) target = `https://${target}`;
    if (await send({ action: 'open_url', url: target }, 'Opened on the workstation.')) url = '';
  }

  async function showMessage(e: SubmitEvent) {
    e.preventDefault();
    const body = message.trim();
    if (!body) return;
    if (await send({ action: 'show_message', title: `Message from ${hub.settings.deviceName ?? 'your phone'}`, body }, 'Message shown.'))
      message = '';
  }
</script>

{#if !online}
  <p class="empty">Controls are available while the workstation is online.</p>
{:else}
  {#if pending}
    <div class="pending" role="status">
      <span>{pending.restart ? 'Restarting' : 'Shutting down'} {when(pending.at_ms)}</span>
      <button disabled={busy !== null} onclick={() => send({ action: 'cancel_shutdown' }, 'Cancelled.')}>Cancel</button>
    </div>
  {/if}

  {#if notice}
    <p class="notice" class:error={notice.error} role="status">{notice.text}</p>
  {/if}

  {#if caps.quick_controls.write}
    <section class="panel">
      <h2>Quick controls</h2>
      <div class="grid">
        {#if caps.quick_controls.write}
        <button disabled={busy !== null} onclick={() => send({ action: 'lock' }, 'Locked.')}>Lock</button>
        <button disabled={busy !== null} onclick={() => send({ action: 'display_off' }, 'Display off.')}>Display off</button>
        {/if}
      </div>

      {#if caps.quick_controls.write}
      <form class="inline" onsubmit={openUrl}>
        <input bind:value={url} placeholder="Open a link on {ws.info.name}" inputmode="url" autocapitalize="off" autocorrect="off" spellcheck="false" />
        <button type="submit" disabled={!url.trim() || busy !== null}>Open</button>
      </form>
      <form class="inline" onsubmit={showMessage}>
        <input bind:value={message} placeholder="Show a message on its screen" maxlength="500" />
        <button type="submit" disabled={!message.trim() || busy !== null}>Send</button>
      </form>
      {/if}
    </section>
  {/if}

  {#if any(caps.commands)}
    <QuickCommands {ws} />
  {/if}

  {#if caps.launch_apps.write}
    <AppLauncher {ws} />
  {/if}

  {#if any(caps.clipboard)}
    <Clipboard {ws} />
  {/if}

  {#if caps.power.write}
    <section class="panel">
      <h2>Power</h2>
      <div class="grid power">
        <button disabled={busy !== null} onclick={() => openConfirm('sleep')}>Sleep</button>
        {#if !isMac}<button disabled={busy !== null} onclick={() => openConfirm('hibernate')}>Hibernate</button>{/if}
        <button disabled={busy !== null} onclick={() => openConfirm('sign_out')}>Sign out</button>
        <button class="warn" disabled={busy !== null} onclick={() => openConfirm('restart')}>Restart</button>
        <button class="danger" disabled={busy !== null} onclick={() => openConfirm('shutdown')}>Shut down</button>
      </div>
    </section>
  {/if}

  {#if !caps.power.write && !caps.quick_controls.write && !caps.launch_apps.write && !any(caps.commands) && !any(caps.clipboard)}
    <p class="empty">Controls are turned off on this workstation (tray icon → Open settings).</p>
  {/if}
{/if}

<Schedules {ws} {hubOnline} />

{#if confirm}
  <div class="sheet-backdrop" role="presentation" onclick={() => (confirm = null)}></div>
  <div class="sheet" role="dialog" aria-modal="true" aria-label="{LABELS[confirm]} {ws.info.name}">
    <h3>{LABELS[confirm]} {ws.info.name}?</h3>
    {#if confirm === 'shutdown' || confirm === 'restart'}
      <div class="delays" role="radiogroup" aria-label="When">
        {#each DELAYS as [secs, label] (secs)}
          <button role="radio" aria-checked={delay === secs} class:on={delay === secs} onclick={() => (delay = secs)}>{label}</button>
        {/each}
      </div>
      {#if delay === AT_TIME}
        <label class="at">At <input type="time" bind:value={atTime} required /></label>
      {/if}
      <p class="muted">Unsaved work on {ws.info.name} may be lost.{delay ? ' You can cancel until then.' : ''}</p>
    {:else if confirm === 'sign_out'}
      <p class="muted">Open apps will be closed. Unsaved work may be lost.</p>
    {:else}
      <p class="muted">It will be offline until it wakes up.</p>
    {/if}
    <div class="actions">
      <button onclick={() => (confirm = null)}>Cancel</button>
      <button class="primary" class:danger={confirm === 'shutdown'} disabled={busy !== null} onclick={confirmPower}>
        {busy ? 'Sending…' : confirm === 'shutdown' || confirm === 'restart'
          ? `${LABELS[confirm]} ${delay === 0 ? 'now' : delay === AT_TIME ? `at ${atTime}` : `in ${DELAYS.find(([s]) => s === delay)?.[1]}`}`
          : LABELS[confirm]}
      </button>
    </div>
  </div>
{/if}

<style>
  .at {
    display: flex;
    align-items: center;
    gap: 10px;
    color: var(--muted);
  }
  .at input {
    font: inherit;
    font-size: 16px;
    color: var(--text);
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 8px 10px;
  }
  .panel {
    background: var(--glass);
    border: 1px solid var(--line);
    border-radius: var(--r-lg);
    padding: 14px 16px;
    margin-bottom: 12px;
    display: grid;
    gap: 12px;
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
    grid-template-columns: repeat(4, 1fr);
    gap: 8px;
  }
  .grid.power {
    grid-template-columns: repeat(auto-fit, minmax(96px, 1fr));
  }
  button {
    font: inherit;
    font-size: 15px;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 12px 6px;
    touch-action: manipulation;
  }
  button:disabled {
    opacity: 0.5;
  }
  button.warn {
    color: var(--warn);
  }
  button.danger {
    color: var(--bad);
  }
  .inline {
    display: flex;
    gap: 8px;
  }
  .inline input {
    flex: 1;
    min-width: 0;
    font: inherit;
    font-size: 16px;
    color: var(--text);
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 10px 12px;
  }
  .inline button {
    padding: 10px 14px;
  }
  .pending {
    display: flex;
    align-items: center;
    gap: 12px;
    background: color-mix(in srgb, var(--warn) 15%, var(--bg));
    border: 1px solid color-mix(in srgb, var(--warn) 45%, transparent);
    border-radius: var(--r-md);
    padding: 10px 12px;
    margin-bottom: 12px;
    font-size: 14px;
  }
  .pending span {
    flex: 1;
  }
  .pending button {
    padding: 8px 14px;
  }
  .notice {
    font-size: 14px;
    background: var(--accent-soft);
    border-radius: var(--r-md);
    padding: 8px 12px;
    margin: 0 0 12px;
  }
  .notice.error {
    background: color-mix(in srgb, var(--bad) 15%, var(--bg));
    color: var(--bad);
  }
  .empty,
  .muted {
    color: var(--muted);
  }
  .empty {
    text-align: center;
    padding: 32px 16px;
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
    z-index: 21;
    background: var(--surface);
    border-top: 1px solid var(--border);
    border-radius: var(--r-lg) var(--r-lg) 0 0;
    padding: 18px 16px calc(18px + env(safe-area-inset-bottom));
    max-width: 640px;
    margin: 0 auto;
  }
  .sheet h3 {
    margin: 0 0 12px;
    font-size: 18px;
  }
  .sheet p {
    font-size: 14px;
    margin: 10px 0 0;
  }
  .delays {
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: 8px;
  }
  .delays button {
    padding: 10px 6px;
  }
  .delays button.on {
    border-color: var(--accent);
    background: var(--accent-soft);
  }
  .actions {
    display: flex;
    gap: 8px;
    margin-top: 16px;
  }
  .actions button {
    flex: 1;
  }
  .actions .primary {
    background: var(--accent);
    border-color: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
    font-weight: 600;
  }
  .actions .primary.danger {
    background: var(--bad);
    border-color: var(--bad);
    color: #fff;
  }
</style>
