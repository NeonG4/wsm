<script lang="ts">
  import type { WorkstationView } from '../lib/protocol';
  import { ago, batteryLabel, bytes, osTheme, presenceLabel } from '../lib/format';
  import Meter from './Meter.svelte';

  let { ws, now, hubOnline }: { ws: WorkstationView; now: number; hubOnline: boolean } = $props();

  const theme = $derived(osTheme[ws.info.os]);
  // With the hub unreachable we can't vouch for any workstation's state.
  const online = $derived(hubOnline && ws.presence === 'online');
  const s = $derived(ws.stats);
</script>

<a class="card hud" class:offline={!online} class:live={online} href="#/w/{encodeURIComponent(ws.info.id)}" style:--os={theme.color}>
  <div class="head">
    <span class="dot {hubOnline ? ws.presence : 'unknown'}"></span>
    <strong class="name">{ws.info.name}</strong>
    {#if ws.info.is_primary}<span class="tag">Hub</span>{/if}
    <span class="os">{theme.label}</span>
  </div>

  {#if online && s}
    <div class="meters">
      <Meter label="CPU" value={s.cpu_percent} />
      <Meter
        label="Memory"
        value={(s.mem_used_bytes / s.mem_total_bytes) * 100}
        detail="{bytes(s.mem_used_bytes)} / {bytes(s.mem_total_bytes)}"
      />
      {#if s.gpus?.length}
        {@const busiest = s.gpus.reduce((a, b) => ((b.utilization_percent ?? 0) > (a.utilization_percent ?? 0) ? b : a))}
        <Meter label="GPU" value={busiest.utilization_percent ?? 0} />
      {/if}
      {#if s.battery}
        <Meter label="Battery" value={s.battery.percent} detail={batteryLabel(s.battery)} invert />
      {/if}
    </div>
    {#if ws.pending_power}
      <p class="sub warn">{ws.pending_power.restart ? 'Restart' : 'Shutdown'} scheduled</p>
    {/if}
  {:else if online}
    <p class="sub">Online · {ws.capabilities.stats.read ? 'waiting for stats…' : 'stats turned off on this workstation'}</p>
  {:else if !hubOnline}
    <p class="sub">Status unknown while the hub is unreachable</p>
  {:else}
    <p class="sub">{presenceLabel[ws.presence]} · last seen {ago(ws.last_seen_ms, now)}</p>
  {/if}
</a>

<style>
  .card {
    display: block;
    color: inherit;
    text-decoration: none;
    background:
      linear-gradient(90deg, color-mix(in srgb, var(--os) 10%, transparent), transparent 40%),
      var(--glass);
    border: 1px solid var(--line);
    border-left: 3px solid var(--os);
    border-radius: var(--r-lg);
    padding: 14px 16px;
    transition:
      opacity 0.3s,
      box-shadow 0.3s;
  }
  .card.live {
    box-shadow:
      -6px 0 18px -10px var(--os),
      0 0 24px -16px var(--accent);
  }
  .card:active {
    background: var(--surface-active);
  }
  .card.offline {
    opacity: 0.55;
    filter: saturate(0.4);
  }
  .head {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }
  .name {
    font-family: var(--font-display);
    font-weight: 600;
    letter-spacing: 0.05em;
    font-size: 15px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .tag {
    font-family: var(--font-mono);
    text-transform: uppercase;
    letter-spacing: 0.1em;
    font-size: 10px;
    padding: 2px 6px;
    border: 1px solid var(--line);
    border-radius: var(--r-sm);
    background: var(--accent-soft);
    color: var(--accent);
  }
  .os {
    margin-left: auto;
    font-family: var(--font-mono);
    text-transform: uppercase;
    letter-spacing: 0.08em;
    font-size: 10px;
    color: var(--os);
    border: 1px solid color-mix(in srgb, var(--os) 50%, transparent);
    border-radius: 999px;
    padding: 2px 8px;
    flex-shrink: 0;
  }
  .meters {
    display: grid;
    gap: 10px;
    margin-top: 12px;
  }
  .sub {
    margin: 8px 0 0;
    color: var(--muted);
    font-family: var(--font-mono);
    font-size: 12px;
  }
  .sub.warn {
    color: var(--warn);
  }
</style>
