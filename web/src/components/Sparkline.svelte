<script lang="ts">
  // Values are percentages (0–100), drawn right-aligned so new samples enter from the right.
  let { values, capacity = 60, color = 'var(--accent)' }: { values: number[]; capacity?: number; color?: string } =
    $props();

  const W = 300;
  const H = 60;
  const points = $derived.by(() => {
    const step = W / (capacity - 1);
    const offset = capacity - values.length;
    return values.map((v, i) => `${((offset + i) * step).toFixed(1)},${(H - (Math.min(100, v) / 100) * H).toFixed(1)}`);
  });
</script>

<svg viewBox="0 0 {W} {H}" preserveAspectRatio="none" aria-hidden="true">
  {#if points.length > 1}
    <polygon points="{points[0].split(',')[0]},{H} {points.join(' ')} {W},{H}" fill={color} opacity="0.15" />
    <polyline points={points.join(' ')} fill="none" stroke={color} stroke-width="2" vector-effect="non-scaling-stroke" />
  {/if}
</svg>

<style>
  svg {
    display: block;
    width: 100%;
    height: 60px;
  }
</style>
