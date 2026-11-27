<script lang="ts">
  import { onDestroy } from 'svelte';
  import { ApiError, hub } from '../lib/hub.svelte';
  import type { WorkstationView } from '../lib/protocol';

  /** A live close-up of the screen around the mouse pointer, so you can see where it's going. */
  let { ws, active }: { ws: WorkstationView; active: boolean } = $props();

  /** Half the captured square's side, in screen pixels: smaller = more zoomed in. */
  const RADII = [60, 100, 150, 250, 400, 700];
  const KEY = 'wsm.cursorZoom';
  /** Shortest gap between frames. */
  const FRAME_MS = 120;

  let level = $state(Math.min(RADII.length - 1, Math.max(0, Number(localStorage.getItem(KEY) ?? 2) || 0)));
  let url = $state<string | null>(null);
  let pointer = $state<{ x: number; y: number } | null>(null);
  let error = $state<string | null>(null);
  let paused = $state(false);

  const base = $derived(`/api/workstations/${encodeURIComponent(ws.info.id)}/cursor`);

  function zoom(by: number) {
    level = Math.min(RADII.length - 1, Math.max(0, level + by));
    try {
      localStorage.setItem(KEY, String(level));
    } catch {
      // Private mode: the zoom just isn't remembered.
    }
  }

  async function frame() {
    const width = Math.min(800, Math.max(240, Math.round(360 * (window.devicePixelRatio || 1))));
    const { blob, headers } = await hub.blob(`${base}?radius=${RADII[level]}&max_width=${width}`);
    const next = URL.createObjectURL(blob);
    if (url) URL.revokeObjectURL(url);
    url = next;
    const [x, y] = (headers.get('x-cursor') ?? '').split(',').map(Number);
    pointer = Number.isFinite(x) && Number.isFinite(y) ? { x, y } : null;
    error = null;
  }

  // Stream while the tab is showing, the app is in front, and nobody paused it.
  $effect(() => {
    if (!active || paused) return;
    let stopped = false;
    (async () => {
      while (!stopped) {
        if (document.visibilityState !== 'visible') {
          await new Promise((r) => setTimeout(r, 500));
          continue;
        }
        const started = Date.now();
        try {
          await frame();
        } catch (e) {
          error = e instanceof ApiError ? e.message : 'Couldn’t see the screen.';
          paused = true;
          break;
        }
        await new Promise((r) => setTimeout(r, Math.max(0, FRAME_MS - (Date.now() - started))));
      }
    })();
    return () => {
      stopped = true;
    };
  });

  // Pinch on the close-up to zoom it.
  const touches = new Map<number, { x: number; y: number }>();
  let pinchStart = 0;
  let pinchLevel = 0;
  function spread() {
    const [a, b] = [...touches.values()];
    return a && b ? Math.hypot(a.x - b.x, a.y - b.y) : 0;
  }
  function down(e: PointerEvent) {
    touches.set(e.pointerId, { x: e.clientX, y: e.clientY });
    if (touches.size === 2) {
      pinchStart = spread();
      pinchLevel = level;
    }
  }
  function move(e: PointerEvent) {
    if (!touches.has(e.pointerId)) return;
    touches.set(e.pointerId, { x: e.clientX, y: e.clientY });
    if (touches.size === 2 && pinchStart > 0) {
      // Spread fingers = closer in (smaller radius); every 1.6× is one step.
      const steps = Math.round(Math.log(spread() / pinchStart) / Math.log(1.6));
      const target = Math.min(RADII.length - 1, Math.max(0, pinchLevel - steps));
      if (target !== level) zoom(target - level);
    }
  }
  function up(e: PointerEvent) {
    touches.delete(e.pointerId);
    if (touches.size < 2) pinchStart = 0;
  }

  onDestroy(() => {
    if (url) URL.revokeObjectURL(url);
  });
</script>

<section class="panel">
  <div class="head">
    <h2>Pointer close-up</h2>
    <div class="zoom" role="group" aria-label="Close-up zoom">
      <button onclick={() => zoom(1)} disabled={level === RADII.length - 1} aria-label="Show more around the pointer">−</button>
      <button onclick={() => zoom(-1)} disabled={level === 0} aria-label="Zoom in on the pointer">+</button>
      <button onclick={() => (paused = !paused)} aria-pressed={paused}>{paused ? 'Resume' : 'Pause'}</button>
    </div>
  </div>
  {#if error}<p class="error">{error}</p>{/if}
  <div
    class="view"
    role="img"
    aria-label="The screen around the pointer on {ws.info.name}"
    onpointerdown={down}
    onpointermove={move}
    onpointerup={up}
    onpointercancel={up}
  >
    {#if url}
      <img src={url} alt="" draggable="false" />
      {#if pointer}
        <svg class="pointer" style:left="{pointer.x * 100}%" style:top="{pointer.y * 100}%" viewBox="0 0 24 24" aria-hidden="true">
          <path d="M3 2 L3 19 L8 14.5 L11.5 22 L14.5 20.7 L11 13.3 L17.5 13.3 Z" />
        </svg>
      {/if}
    {:else if !error}
      <span class="muted">Looking…</span>
    {/if}
  </div>
</section>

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
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  h2 {
    font-size: 13px;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--muted);
    margin: 0;
    font-weight: 600;
  }
  .zoom {
    display: flex;
    gap: 4px;
  }
  .zoom button {
    font: inherit;
    font-size: 14px;
    min-width: 34px;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    padding: 4px 10px;
    touch-action: manipulation;
  }
  .zoom button:disabled {
    opacity: 0.4;
  }
  .view {
    position: relative;
    width: 100%;
    max-width: 360px;
    aspect-ratio: 1;
    margin: 0 auto;
    border-radius: var(--r-md);
    overflow: hidden;
    background: #000;
    border: 1px solid var(--border);
    display: grid;
    place-items: center;
    touch-action: pan-y;
    user-select: none;
    -webkit-user-select: none;
  }
  .view img {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    object-fit: fill;
    pointer-events: none;
  }
  .pointer {
    position: absolute;
    width: 22px;
    height: 22px;
    margin: -2px 0 0 -3px;
    pointer-events: none;
    filter: drop-shadow(0 1px 2px rgba(0, 0, 0, 0.7));
  }
  .pointer path {
    fill: #fff;
    stroke: #000;
    stroke-width: 1.4;
    stroke-linejoin: round;
  }
  .muted {
    color: var(--muted);
    font-size: 14px;
  }
  .error {
    color: var(--bad);
    font-size: 14px;
    margin: 0;
  }
</style>
