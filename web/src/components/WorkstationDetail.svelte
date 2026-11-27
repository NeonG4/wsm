<script lang="ts">
  import { any, type WorkstationView } from '../lib/protocol';
  import { ago, batteryLabel, bytes, duration, gpuName, osTheme, percent, presenceLabel, rate } from '../lib/format';
  import ActivityLog from './ActivityLog.svelte';
  import Controls from './Controls.svelte';
  import LocationPanel from './LocationPanel.svelte';
  import Meter from './Meter.svelte';
  import Processes from './Processes.svelte';
  import Sparkline from './Sparkline.svelte';
  import Terminal from './Terminal.svelte';
  import Files from './Files.svelte';
  import Services from './Services.svelte';
  import Queue from './Queue.svelte';
  import View from './View.svelte';
  import Remote from './Remote.svelte';
  import WakeButton from './WakeButton.svelte';
  import MuseButton from './MuseButton.svelte';
  import AlertRulesEditor from './AlertRulesEditor.svelte';
  import Health from './Health.svelte';
  import History from './History.svelte';
  import { push } from '../lib/push.svelte';

  let {
    ws,
    history,
    now,
    hubOnline,
    assistantOn = false,
  }: { ws: WorkstationView; history: number[]; now: number; hubOnline: boolean; assistantOn?: boolean } = $props();

  type Tab = 'stats' | 'processes' | 'terminal' | 'controls' | 'remote' | 'services' | 'files' | 'queue';
  // The screen (and camera) sit above the trackpad, keyboard and media in one Remote tab.
  const canView = $derived(ws.capabilities.screen.read || ws.capabilities.camera.read);
  const canControl = $derived(ws.capabilities.input.write || any(ws.capabilities.media));
  const tabs = $derived(
    (
      [
        ['stats', 'Stats', ws.capabilities.stats.read],
        ['processes', 'Processes', ws.capabilities.processes.read],
        ['terminal', 'Terminal', ws.capabilities.terminal.write],
        ['remote', 'Remote', canView || canControl],
        ['files', 'Files', any(ws.capabilities.files)],
        ['services', 'Services', any(ws.capabilities.services)],
        [
          'controls',
          'Controls',
          ws.capabilities.power.write ||
            (!ws.info.is_primary && (ws.info.mac_addresses?.length ?? 0) > 0) ||
            ws.capabilities.quick_controls.write ||
            ws.capabilities.launch_apps.write ||
            any(ws.capabilities.commands) ||
            any(ws.capabilities.clipboard),
        ],
        // Notifying the phone needs nothing from the workstation.
        ['queue', 'Queue', true],
      ] as const
    ).filter(([, , enabled]) => enabled),
  );
  let chosen = $state<Tab>('stats');
  // If the workstation turns a feature off while we're looking at it, fall back to the first tab.
  const tab = $derived(tabs.some(([t]) => t === chosen) ? chosen : tabs[0]?.[0]);

  // The terminal stays alive (hidden) while you look at other tabs; it's torn down when the
  // feature is turned off or you leave this workstation.
  let terminalStarted = $state(false);
  $effect(() => {
    if (tab === 'terminal') terminalStarted = true;
    if (!ws.capabilities.terminal.write) terminalStarted = false;
  });

  const theme = $derived(osTheme[ws.info.os]);
  const s = $derived(ws.stats);
  const online = $derived(hubOnline && ws.presence === 'online');

  // This workstation's alerts, in a sheet from the bell.
  let alertsOpen = $state(false);
  const alertsOn = $derived(push.state === 'on' && !!push.prefs && !push.prefs.muted.includes(ws.info.id));
  function openAlerts() {
    push.refresh();
    alertsOpen = true;
  }
</script>

<header style:--os={theme.color}>
  <div class="top">
    <a class="back" href="#/" aria-label="Back to all workstations">‹ All</a>
    <button class="bell" class:off={!alertsOn} onclick={openAlerts} aria-label="Alerts for {ws.info.name}">
      <svg viewBox="0 0 24 24" width="22" height="22" aria-hidden="true">
        <path fill="currentColor" d="M12 22a2.5 2.5 0 0 0 2.45-2h-4.9A2.5 2.5 0 0 0 12 22zm7-6V11a7 7 0 0 0-5.5-6.84V3.5a1.5 1.5 0 0 0-3 0v.66A7 7 0 0 0 5 11v5l-2 2v1h18v-1z" />
        {#if !alertsOn}<path d="M3 3l18 18" stroke="currentColor" stroke-width="2" stroke-linecap="round" />{/if}
      </svg>
    </button>
  </div>
  <h1>{ws.info.name}</h1>
  <p class="meta">
    <span class="dot {hubOnline ? ws.presence : 'unknown'}"></span>
    {#if !hubOnline}
      Status unknown
    {:else}
      {presenceLabel[ws.presence]}{#if !online} · last seen {ago(ws.last_seen_ms, now)}{/if}
    {/if}
    · <span class="os">{theme.label}</span>
  </p>
  {#if hubOnline && !online && !ws.info.is_primary && ws.info.mac_addresses?.length}
    <WakeButton {ws} />
  {/if}
  {#if assistantOn && hubOnline && ws.info.is_primary}
    <!-- Muse works in ~/muse on the hub's machine, so it lives on the primary workstation. -->
    <MuseButton />
  {/if}
</header>

{#if tabs.length > 1}
  <nav class="tabs">
    {#each tabs as [id, label] (id)}
      <button class:active={tab === id} onclick={() => (chosen = id)}>{label}</button>
    {/each}
  </nav>
{/if}

{#if tabs.length === 0}
  <p class="empty">Every feature is turned off on this workstation. Change that in its tray settings.</p>
{:else if tab === 'stats'}
  {#if s}
    <section class="panel" class:stale={!online}>
      <div class="big">
        <span class="label">CPU</span>
        <span class="num">{percent(s.cpu_percent)}</span>
      </div>
      <Sparkline values={history} />
      <div class="cores">
        {#each s.cpu_per_core as core, i (i)}
          <div class="core" title="Core {i}: {percent(core)}">
            <div class="core-fill" style:height="{Math.min(100, core)}%"></div>
          </div>
        {/each}
      </div>
    </section>

    {#if s.gpus?.length}
      <section class="panel stack" class:stale={!online}>
        {#each s.gpus as g, i (i)}
          <Meter
            label={gpuName(g.name)}
            value={g.utilization_percent ?? 0}
            detail={[
              g.utilization_percent != null ? `${Math.round(g.utilization_percent)}%` : null,
              g.mem_total_bytes ? `${bytes(g.mem_used_bytes ?? 0)} / ${bytes(g.mem_total_bytes)}` : null,
              g.temperature_c != null ? `${Math.round(g.temperature_c)}°C` : null,
            ]
              .filter(Boolean)
              .join(' · ')}
          />
        {/each}
      </section>
    {/if}

    <section class="panel stack" class:stale={!online}>
      <Meter
        label="Memory"
        value={(s.mem_used_bytes / s.mem_total_bytes) * 100}
        detail="{bytes(s.mem_used_bytes)} / {bytes(s.mem_total_bytes)}"
      />
      {#if s.swap_total_bytes > 0}
        <Meter
          label="Swap"
          value={(s.swap_used_bytes / s.swap_total_bytes) * 100}
          detail="{bytes(s.swap_used_bytes)} / {bytes(s.swap_total_bytes)}"
        />
      {/if}
      {#if s.battery}
        <Meter label="Battery" value={s.battery.percent} detail={batteryLabel(s.battery)} invert />
      {/if}
      {#each s.disks as d (d.mount)}
        <Meter
          label="Disk {d.mount}"
          value={((d.total_bytes - d.available_bytes) / d.total_bytes) * 100}
          detail="{bytes(d.available_bytes)} free of {bytes(d.total_bytes)}"
        />
      {/each}
    </section>

    <History {ws} {assistantOn} />

    <Health {ws} {now} {online} />

    {#if ws.capabilities.location.read}
      <LocationPanel {ws} />
    {/if}

    {#if online}
      <ActivityLog {ws} />
    {/if}

    <section class="panel">
      <dl>
        <dt>Uptime</dt>
        <dd>{duration(s.uptime_secs)}</dd>
        {#if s.net}
          <dt>Network</dt>
          <dd>↓ {rate(s.net.rx_bytes_per_sec)} · ↑ {rate(s.net.tx_bytes_per_sec)}</dd>
        {/if}
        {#if s.temps?.length}
          <dt>Hottest sensor</dt>
          <dd>{Math.round(Math.max(...s.temps.map((t) => t.celsius)))}°C</dd>
        {/if}
        {#if s.load_avg}
          <dt>Load</dt>
          <dd>{s.load_avg.map((l) => l.toFixed(2)).join(' · ')}</dd>
        {/if}
        <dt>System</dt>
        <dd>{ws.info.os_version || theme.label} · {ws.info.arch}</dd>
        {#if ws.info.hostname !== ws.info.name}
          <dt>Host name</dt>
          <dd>{ws.info.hostname}</dd>
        {/if}
      </dl>
    </section>
  {:else}
    <p class="empty">{online ? 'Waiting for stats…' : 'No stats while offline.'}</p>
  {/if}
{:else if tab === 'processes'}
  <Processes {ws} {hubOnline} />
{:else if tab === 'controls'}
  <Controls {ws} {hubOnline} />
{:else if tab === 'files'}
  <Files {ws} {hubOnline} />
{:else if tab === 'services'}
  <Services {ws} {hubOnline} />
{:else if tab === 'queue'}
  <Queue {ws} {hubOnline} {now} />
{:else if tab === 'remote'}
  {#if canView}<View {ws} {hubOnline} active />{/if}
  {#if canControl}<Remote {ws} {hubOnline} active />{/if}
{:else if tab === 'terminal' && !online}
  <p class="empty">The terminal is available while the workstation is online.</p>
{/if}

{#if terminalStarted && online}
  <div hidden={tab !== 'terminal'}>
    <Terminal {ws} active={tab === 'terminal'} />
  </div>
{/if}

{#if alertsOpen}
  <div class="sheet-backdrop" role="presentation" onclick={() => (alertsOpen = false)}></div>
  <div class="sheet" role="dialog" aria-modal="true" aria-label="Alerts for {ws.info.name}">
    {#if push.state === 'on' && push.prefs}
      <AlertRulesEditor {ws} />
    {:else}
      <p class="sheet-note">Turn notifications on in <a href="#/settings" onclick={() => (alertsOpen = false)}>Settings</a> first.</p>
    {/if}
    <button class="sheet-done" onclick={() => (alertsOpen = false)}>Done</button>
  </div>
{/if}

<style>
  .top {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }
  .bell {
    display: flex;
    color: var(--muted);
    background: none;
    border: 0;
    padding: 4px 6px;
    margin-right: -6px;
    cursor: pointer;
  }
  .bell.off {
    opacity: 0.6;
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
    max-height: 85vh;
    overflow-y: auto;
    margin: 0 auto;
    background: var(--surface);
    border-top: 1px solid var(--border);
    border-radius: var(--r-lg) var(--r-lg) 0 0;
    padding: 18px 16px calc(18px + env(safe-area-inset-bottom));
    z-index: 21;
    display: grid;
    gap: 12px;
  }
  .sheet-note {
    margin: 0;
    color: var(--muted);
  }
  .sheet-note a {
    color: var(--accent);
  }
  .sheet-done {
    font: inherit;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 10px 14px;
  }
  header {
    margin-bottom: 12px;
  }
  .back {
    color: var(--accent);
    text-decoration: none;
    font-size: 17px;
    display: inline-block;
    padding: 6px 0;
  }
  h1 {
    margin: 4px 0;
    font-size: 22px;
    overflow-wrap: anywhere;
  }
  .meta {
    margin: 0;
    color: var(--muted);
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }
  .os {
    color: var(--os);
  }
  .tabs {
    display: flex;
    gap: 4px;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 3px;
    margin-bottom: 12px;
  }
  .tabs {
    overflow-x: auto;
    scrollbar-width: none;
  }
  .tabs::-webkit-scrollbar {
    display: none;
  }
  .tabs button {
    flex: 1 0 auto;
    white-space: nowrap;
    background: none;
    border: 0;
    color: var(--muted);
    font: inherit;
    font-family: var(--font-mono);
    font-size: 11px;
    text-transform: uppercase;
    letter-spacing: 0.1em;
    padding: 9px 10px;
    border-radius: var(--r-sm);
  }
  .tabs button.active {
    background: var(--accent-soft);
    color: var(--accent);
    box-shadow:
      inset 0 -2px 0 var(--accent),
      0 6px 14px -8px var(--accent);
    text-shadow: 0 0 8px rgba(56, 232, 255, 0.6);
  }
  .panel {
    background: var(--glass);
    border: 1px solid var(--line);
    border-radius: var(--r-lg);
    padding: 14px 16px;
    margin-bottom: 12px;
  }
  .panel.stale {
    opacity: 0.6;
  }
  .stack {
    display: grid;
    gap: 14px;
  }
  .big {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
  }
  .big .label {
    color: var(--muted);
  }
  .big .num {
    font-family: var(--font-mono);
    font-size: 32px;
    font-weight: 600;
    color: var(--accent);
    text-shadow: 0 0 14px rgba(56, 232, 255, 0.45);
    font-variant-numeric: tabular-nums;
  }
  .cores {
    display: flex;
    gap: 3px;
    height: 28px;
    margin-top: 8px;
  }
  .core {
    flex: 1;
    background: var(--border);
    border-radius: 2px;
    display: flex;
    align-items: flex-end;
    overflow: hidden;
  }
  .core-fill {
    width: 100%;
    background: linear-gradient(to top, var(--accent-2), var(--accent));
    box-shadow: 0 0 8px rgba(56, 232, 255, 0.5);
    transition: height 0.4s ease;
  }
  dl {
    display: grid;
    grid-template-columns: auto 1fr;
    gap: 8px 16px;
    margin: 0;
    font-size: 14px;
  }
  dt {
    color: var(--muted);
  }
  dd {
    margin: 0;
    text-align: right;
    overflow-wrap: anywhere;
  }
  .empty {
    color: var(--muted);
    text-align: center;
    padding: 32px 16px;
  }
</style>
