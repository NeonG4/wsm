<script lang="ts">
  import { ApiError, hub } from '../lib/hub.svelte';
  import { rate } from '../lib/format';
  import type { HistoryAnswer, MinuteStats, WorkstationView } from '../lib/protocol';

  /** Charts of the hub's stats history, and a week of "when was it on / in use". */
  let { ws, assistantOn = false }: { ws: WorkstationView; assistantOn?: boolean } = $props();

  const RANGES = [
    [6, '6 h'],
    [24, '24 h'],
    [24 * 7, '7 days'],
    [24 * 14, '14 days'],
  ] as const;
  let hours = $state<number>(24);
  let data = $state<HistoryAnswer | null>(null);
  let week = $state<HistoryAnswer | null>(null);
  let error = $state<string | null>(null);
  let picked = $state<number | null>(null);
  let unsupported = $state(false);

  const base = $derived(`/api/workstations/${encodeURIComponent(ws.info.id)}/history`);

  $effect(() => {
    const h = hours;
    picked = null;
    hub
      .api<HistoryAnswer>(`${base}?hours=${h}`)
      .then((d) => {
        data = d;
        error = null;
      })
      .catch((e) => {
        // A hub from before history charts: just don't show them.
        if (e instanceof ApiError && e.status === 404) unsupported = true;
        else error = e instanceof ApiError ? e.message : 'Couldn’t load the history.';
      });
  });
  $effect(() => {
    hub
      .api<HistoryAnswer>(`${base}?hours=168&bucket=15`)
      .then((d) => (week = d))
      .catch(() => (week = null));
  });

  type Series = { key: string; label: string; unit: string; color: string; value: (p: MinuteStats) => number | null; peak?: (p: MinuteStats) => number | null; max?: number; fmt: (v: number) => string };
  const pct = (v: number) => `${Math.round(v)}%`;
  const SERIES: Series[] = [
    { key: 'cpu', label: 'CPU', unit: '%', color: 'var(--accent)', value: (p) => p.cpu_avg, peak: (p) => p.cpu_max, max: 100, fmt: pct },
    { key: 'mem', label: 'Memory', unit: '%', color: '#c084fc', value: (p) => p.mem_avg, max: 100, fmt: pct },
    { key: 'gpu', label: 'GPU', unit: '%', color: '#34d399', value: (p) => p.gpu_avg, max: 100, fmt: pct },
    { key: 'temp', label: 'Hottest sensor', unit: '°C', color: 'var(--warn)', value: (p) => p.temp_max, fmt: (v) => `${Math.round(v)}°C` },
    { key: 'net', label: 'Network', unit: '', color: '#38bdf8', value: (p) => (p.rx_avg ?? 0) + (p.tx_avg ?? 0) || null, fmt: (v) => rate(v) },
  ];

  const points = $derived(data?.points ?? []);
  const shown = $derived(SERIES.filter((s) => points.some((p) => s.value(p) != null)));
  const span = $derived.by(() => {
    const end = Math.floor(Date.now() / 60000);
    return { start: end - hours * 60, end };
  });

  const W = 320;
  const H = 70;
  function x(minute: number) {
    return ((minute - span.start) / Math.max(1, span.end - span.start)) * W;
  }
  function path(s: Series, get: (p: MinuteStats) => number | null): string {
    const top = s.max ?? Math.max(1, ...points.map((p) => (s.peak ?? s.value)(p) ?? 0)) * 1.1;
    let d = '';
    let gap = true;
    let prev = -Infinity;
    for (const p of points) {
      const v = get(p);
      // Break the line where the workstation was off (no data for a while).
      if (v == null || p.minute - prev > (data?.bucket_minutes ?? 1) * 3) gap = true;
      prev = p.minute;
      if (v == null) continue;
      d += `${gap ? 'M' : 'L'}${x(p.minute).toFixed(1)},${(H - (v / top) * H).toFixed(1)}`;
      gap = false;
    }
    return d;
  }

  function pick(e: PointerEvent, svg: SVGSVGElement) {
    if (!points.length) return;
    const r = svg.getBoundingClientRect();
    const minute = span.start + ((e.clientX - r.left) / r.width) * (span.end - span.start);
    let best = 0;
    for (let i = 1; i < points.length; i++) if (Math.abs(points[i].minute - minute) < Math.abs(points[best].minute - minute)) best = i;
    picked = best;
  }

  const when = (minute: number) =>
    new Date(minute * 60000).toLocaleString([], { weekday: 'short', hour: 'numeric', minute: '2-digit' });
  const sel = $derived(picked != null ? points[picked] : null);
  const askHref = $derived.by(() => {
    if (!sel) return '';
    const facts = shown.map((s) => { const v = s.value(sel); return v == null ? null : `${s.label} ${s.fmt(v)}`; }).filter(Boolean).join(', ');
    const q = `What was going on with ${ws.info.name} around ${when(sel.minute)}? The history shows ${facts}.`;
    return `#/ask?q=${encodeURIComponent(q)}`;
  });

  // The week, by day: 96 quarter-hours each, coloured by in use / on / off.
  const days = $derived.by(() => {
    const byMinute = new Map((week?.points ?? []).map((p) => [p.minute, p]));
    const out: { label: string; cells: ('use' | 'on' | 'off' | 'future')[] }[] = [];
    const today = new Date();
    today.setHours(0, 0, 0, 0);
    const nowMin = Date.now() / 60000;
    for (let d = 6; d >= 0; d--) {
      const day = new Date(today.getTime() - d * 86400000);
      const startMin = Math.floor(day.getTime() / 60000);
      const cells: ('use' | 'on' | 'off' | 'future')[] = [];
      for (let q = 0; q < 96; q++) {
        const m = startMin + q * 15;
        // Buckets are aligned to whole quarter-hours since 1970 (UTC), which is local too
        // wherever the offset is a whole number of quarter-hours.
        const p = byMinute.get(Math.floor(m / 15) * 15);
        cells.push(m > nowMin ? 'future' : !p ? 'off' : (p.active ?? 0) >= 0.3 ? 'use' : 'on');
      }
      out.push({ label: d === 0 ? 'Today' : day.toLocaleDateString([], { weekday: 'short' }), cells });
    }
    return out;
  });
  const knowsUse = $derived((week?.points ?? []).some((p) => p.active != null));
</script>

{#if !unsupported}
<section class="panel">
  <div class="head">
    <h2>History</h2>
    <div class="ranges" role="group" aria-label="Time range">
      {#each RANGES as [h, label] (h)}
        <button class:active={hours === h} onclick={() => (hours = h)}>{label}</button>
      {/each}
    </div>
  </div>
  {#if error}
    <p class="muted">{error}</p>
  {:else if !data}
    <p class="muted">Loading…</p>
  {:else if !points.length}
    <p class="muted">No history yet. The hub keeps a minute-by-minute record for two weeks.</p>
  {:else}
    {#each shown as s (s.key)}
      <div class="chart">
        <div class="label">
          <span>{s.label}</span>
          {#if sel && s.value(sel) != null}<b>{s.fmt(s.value(sel)!)}</b>{/if}
        </div>
        <svg
          viewBox="0 0 {W} {H}"
          preserveAspectRatio="none"
          role="img"
          aria-label="{s.label} over the last {hours} hours"
          onpointerdown={(e) => pick(e, e.currentTarget)}
          onpointermove={(e) => e.buttons && pick(e, e.currentTarget)}
        >
          {#if s.peak}<path d={path(s, s.peak)} stroke={s.color} stroke-opacity="0.3" fill="none" stroke-width="1" vector-effect="non-scaling-stroke" />{/if}
          <path d={path(s, s.value)} stroke={s.color} fill="none" stroke-width="1.6" vector-effect="non-scaling-stroke" />
          {#if sel}<line x1={x(sel.minute)} x2={x(sel.minute)} y1="0" y2={H} stroke="var(--muted)" stroke-width="1" vector-effect="non-scaling-stroke" />{/if}
        </svg>
      </div>
    {/each}
    {#if sel}
      <p class="picked">
        <span>{when(sel.minute)}{sel.active != null ? ` · ${sel.active >= 0.3 ? 'in use' : 'idle'}` : ''}</span>
        {#if assistantOn}<a href={askHref}>Ask Claude about this</a>{/if}
      </p>
    {:else}
      <p class="muted small">Tap a chart to see a moment.</p>
    {/if}
  {/if}
</section>
{/if}

{#if week?.points.length}
  <section class="panel">
    <h2>This week</h2>
    <div class="week">
      {#each days as d (d.label)}
        <span class="day">{d.label}</span>
        <div class="cells">
          {#each d.cells as c, i (i)}<span class="cell {c}"></span>{/each}
        </div>
      {/each}
      <span></span>
      <div class="hours"><span>0</span><span>6</span><span>12</span><span>18</span><span>24</span></div>
    </div>
    <p class="legend">
      {#if knowsUse}<span><i class="cell use"></i>in use</span>{/if}
      <span><i class="cell on"></i>{knowsUse ? 'on, idle' : 'on'}</span>
      <span><i class="cell off"></i>off or asleep</span>
    </p>
  </section>
{/if}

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
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
  }
  h2 {
    font-size: 17px;
    margin: 0 0 8px;
  }
  .ranges {
    display: flex;
    gap: 2px;
    background: var(--bg);
    border-radius: var(--r-sm);
    padding: 2px;
    margin-bottom: 8px;
  }
  .ranges button {
    font: inherit;
    font-size: 13px;
    background: none;
    border: 0;
    color: var(--muted);
    padding: 4px 8px;
    border-radius: var(--r-sm);
  }
  .ranges button.active {
    background: var(--surface-active);
    color: var(--text);
  }
  .chart {
    margin-top: 6px;
  }
  .label {
    display: flex;
    justify-content: space-between;
    font-size: 13px;
    color: var(--muted);
  }
  .label b {
    color: var(--text);
    font-variant-numeric: tabular-nums;
  }
  svg {
    width: 100%;
    height: 60px;
    display: block;
    touch-action: pan-y;
    border-bottom: 1px solid var(--border);
  }
  .picked {
    margin: 8px 0 0;
    font-size: 14px;
    display: flex;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
  }
  .picked a {
    color: var(--accent);
  }
  .muted {
    color: var(--muted);
  }
  .small {
    font-size: 13px;
    margin: 8px 0 0;
  }
  .week {
    display: grid;
    grid-template-columns: auto 1fr;
    gap: 4px 8px;
    align-items: center;
  }
  .day {
    font-size: 12px;
    color: var(--muted);
  }
  .cells {
    display: grid;
    grid-template-columns: repeat(96, 1fr);
    height: 14px;
  }
  .cell {
    display: inline-block;
  }
  .cells .cell {
    height: 100%;
  }
  .cell.use {
    background: var(--accent);
  }
  .cell.on {
    background: color-mix(in srgb, var(--accent) 30%, var(--surface-active));
  }
  .cell.off {
    background: var(--bg);
  }
  .cell.future {
    background: transparent;
  }
  .hours {
    display: flex;
    justify-content: space-between;
    font-size: 11px;
    color: var(--muted);
  }
  .legend {
    display: flex;
    gap: 14px;
    font-size: 12px;
    color: var(--muted);
    margin: 10px 0 0;
    flex-wrap: wrap;
  }
  .legend i {
    width: 10px;
    height: 10px;
    border-radius: 2px;
    margin-right: 4px;
    vertical-align: -1px;
    border: 1px solid var(--border);
  }
</style>
