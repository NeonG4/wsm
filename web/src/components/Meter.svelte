<script lang="ts">
  import { loadColor } from '../lib/format';

  // `invert`: high is good (battery), so color by how *empty* it is.
  let {
    label,
    value,
    detail = '',
    invert = false,
  }: { label: string; value: number; detail?: string; invert?: boolean } = $props();
  const clamped = $derived(Math.max(0, Math.min(100, value)));
</script>

<div class="meter">
  <div class="top">
    <span class="label">{label}</span>
    <span class="value">{detail || `${Math.round(clamped)}%`}</span>
  </div>
  <div class="track" role="meter" aria-label={label} aria-valuenow={clamped} aria-valuemin={0} aria-valuemax={100}>
    <div class="fill" style:width="{clamped}%" style:background="currentColor" style:color={loadColor(invert ? 100 - clamped : clamped)}></div>
  </div>
</div>

<style>
  .top {
    display: flex;
    justify-content: space-between;
    align-items: baseline;
    margin-bottom: 5px;
  }
  .label {
    font-family: var(--font-mono);
    font-size: 10px;
    text-transform: uppercase;
    letter-spacing: 0.14em;
    color: var(--muted);
  }
  .value {
    font-family: var(--font-mono);
    font-size: 12px;
    font-variant-numeric: tabular-nums;
  }
  /* Segmented bar: gaps cut every 6px so it reads like an instrument. */
  .track {
    height: 7px;
    background: color-mix(in srgb, var(--border) 70%, transparent);
    -webkit-mask-image: repeating-linear-gradient(90deg, #000 0 4px, transparent 4px 6px);
    mask-image: repeating-linear-gradient(90deg, #000 0 4px, transparent 4px 6px);
    overflow: hidden;
  }
  .fill {
    height: 100%;
    box-shadow: 0 0 10px currentColor;
    filter: drop-shadow(0 0 4px currentColor);
    transition: width 0.4s ease;
  }
</style>
