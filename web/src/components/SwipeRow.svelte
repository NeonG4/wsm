<script module lang="ts">
  // Only one row is open at a time, like iOS Mail.
  let closeOpen: (() => void) | null = null;
</script>

<script lang="ts">
  import type { Snippet } from 'svelte';

  /**
   * iOS-style swipe-to-dismiss row. Works with touch, mouse drag and keyboard (Delete/Backspace).
   *
   * - Swipe left a little: reveals the action button; tap it to run the action.
   * - Swipe left past ~55% (only when `full`): the row slides out, collapses, then `onaction` runs.
   * - Vertical scrolling still works (touch-action: pan-y); a drag never triggers the row's link.
   * - If `onaction` throws, the row comes back.
   *
   * Wiring in AgentsPanel.svelte (not yet done):
   *   import SwipeRow from './SwipeRow.svelte';
   *   async function remove(a: AgentRun) {
   *     const before = agents;
   *     if (a.status !== 'running') agents = agents.filter((x) => x.id !== a.id);
   *     try {
   *       await hub.api(`/api/agents/${encodeURIComponent(a.id)}`, { method: 'DELETE' });
   *       if (a.status === 'running') await load();
   *     } catch (e) {
   *       agents = before;
   *       throw e;
   *     }
   *   }
   *   running:  <SwipeRow label="Stop" full={false} onaction={() => remove(a)}><a class="agent" ...>...</a></SwipeRow>
   *   finished: <SwipeRow label="Remove" onaction={() => remove(a)}><a class="agent" ...>...</a></SwipeRow>
   * Also: `recent` uses .slice(0, 3), so removing one lets the next older agent slide in.
   */
  let {
    label,
    onaction,
    full = true,
    tone = 'danger',
    children,
  }: {
    label: string;
    onaction: () => unknown;
    full?: boolean;
    tone?: 'danger' | 'neutral';
    children: Snippet;
  } = $props();

  const REVEAL = 88; // px the action button takes when the row rests open
  const SLOP = 8; // px before we decide the gesture is horizontal or vertical

  let row: HTMLDivElement;
  let button: HTMLButtonElement;
  let x = $state(0);
  let width = $state(0);
  let dragging = $state(false);
  let removing = $state(false);

  let pointer = -1;
  let startX = 0;
  let startY = 0;
  let base = 0;
  let axis: 'x' | 'y' | null = null;
  let moved = false;

  const isOpen = $derived(!dragging && !removing && x === -REVEAL);
  const armed = $derived(full && width > 0 && -x > width * 0.55);
  const reduced = () => typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches;
  const wait = (ms: number) => new Promise((r) => setTimeout(r, reduced() ? 0 : ms));

  function outside(e: PointerEvent) {
    if (!row?.contains(e.target as Node)) close();
  }

  function close() {
    x = 0;
    if (closeOpen === close) closeOpen = null;
    document.removeEventListener('pointerdown', outside, true);
  }

  function open() {
    if (closeOpen && closeOpen !== close) closeOpen();
    x = -REVEAL;
    closeOpen = close;
    document.addEventListener('pointerdown', outside, true);
  }

  function down(e: PointerEvent) {
    if (removing || (e.pointerType === 'mouse' && e.button !== 0)) return;
    pointer = e.pointerId;
    startX = e.clientX;
    startY = e.clientY;
    base = x;
    axis = null;
    moved = false;
    width = row.offsetWidth;
  }

  function move(e: PointerEvent) {
    if (e.pointerId !== pointer) return;
    const dx = e.clientX - startX;
    const dy = e.clientY - startY;
    if (!axis) {
      if (Math.abs(dx) < SLOP && Math.abs(dy) < SLOP) return;
      axis = Math.abs(dx) > Math.abs(dy) ? 'x' : 'y';
      if (axis === 'y') {
        pointer = -1; // let the page scroll
        return;
      }
      if (closeOpen && closeOpen !== close) closeOpen();
      (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
      dragging = true;
      moved = true;
    }
    e.preventDefault();
    let next = base + dx;
    if (next > 0) next /= 4; // rubber band to the right
    const limit = full ? -width : -REVEAL;
    if (next < limit) next = limit + (next - limit) / 4; // rubber band past the end
    x = next;
  }

  function up(e: PointerEvent) {
    if (e.pointerId !== pointer) return;
    pointer = -1;
    if (!dragging) return;
    dragging = false;
    if (e.type === 'pointerup' && armed) commit();
    else if (-x > REVEAL / 2) open();
    else close();
  }

  // A drag (or a tap while open) must not follow the row's link.
  function clickCapture(e: MouseEvent) {
    if (moved || x !== 0) {
      e.preventDefault();
      e.stopPropagation();
      if (!moved) close();
      moved = false;
    }
  }

  async function commit() {
    if (removing) return;
    removing = true;
    if (closeOpen === close) closeOpen = null;
    document.removeEventListener('pointerdown', outside, true);
    width = row.offsetWidth;
    x = -width; // slide out
    await wait(200);
    try {
      await onaction(); // the parent drops the item from its list
    } catch {
      removing = false; // it failed: bring the row back
      x = 0;
    }
  }

  async function tapAction() {
    if (full) return commit();
    close();
    await onaction();
  }

  function key(e: KeyboardEvent) {
    if (removing) return;
    if (e.key === 'Delete' || e.key === 'Backspace') {
      e.preventDefault();
      if (full) commit();
      else {
        open();
        queueMicrotask(() => button?.focus());
      }
    } else if (e.key === 'Escape' && x !== 0) {
      close();
    }
  }

  $effect(() => () => {
    if (closeOpen === close) closeOpen = null;
    document.removeEventListener('pointerdown', outside, true);
  });
</script>

<div class="swipe" class:removing bind:this={row} onkeydown={key} role="group" aria-label="Swipe left for {label.toLowerCase()}">
  <div class="inner">
    <button
      bind:this={button}
      class="action {tone}"
      class:armed
      style:width="{Math.max(REVEAL, -x)}px"
      tabindex={isOpen ? 0 : -1}
      aria-hidden={!isOpen}
      onclick={tapAction}
    >
      <span>{label}</span>
    </button>
    <div
      class="content"
      class:dragging
      style:transform="translateX({x}px)"
      onpointerdown={down}
      onpointermove={move}
      onpointerup={up}
      onpointercancel={up}
      onclickcapture={clickCapture}
      ondragstart={(e) => e.preventDefault()}
      role="presentation"
    >
      {@render children()}
    </div>
  </div>
</div>

<style>
  .swipe {
    display: grid;
    grid-template-rows: 1fr;
    transition:
      grid-template-rows 0.22s ease,
      opacity 0.22s ease;
  }
  .swipe.removing {
    grid-template-rows: 0fr;
    opacity: 0;
    transition-delay: 0.18s;
    pointer-events: none;
  }
  .inner {
    position: relative;
    overflow: hidden;
    min-height: 0;
  }
  .content {
    position: relative;
    z-index: 1;
    background: var(--surface);
    touch-action: pan-y;
    transition: transform 0.28s cubic-bezier(0.2, 0.8, 0.2, 1);
    will-change: transform;
  }
  .content.dragging {
    transition: none;
    user-select: none;
    -webkit-user-select: none;
    cursor: grabbing;
  }
  .content :global(a) {
    -webkit-user-drag: none;
    -webkit-touch-callout: none;
  }
  .action {
    position: absolute;
    top: 0;
    right: 0;
    bottom: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    border: 0;
    border-radius: 0;
    padding: 0;
    font: inherit;
    font-size: 15px;
    font-weight: 600;
    color: #fff;
    background: var(--bad);
    cursor: pointer;
  }
  .action.neutral {
    background: var(--muted);
  }
  .action span {
    padding: 0 16px;
    white-space: nowrap;
    transition: transform 0.2s ease;
  }
  /* Past the full-swipe point the label jumps to the leading edge, like iOS. */
  .action.armed {
    justify-content: flex-start;
  }
  .swipe:not(.removing) .action:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: -2px;
  }
  @media (prefers-reduced-motion: reduce) {
    .swipe,
    .content,
    .action span {
      transition: none;
    }
  }
</style>
