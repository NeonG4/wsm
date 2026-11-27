<script lang="ts">
  import { onDestroy } from 'svelte';
  import type { Control, MediaInfo, WorkstationView } from '../lib/protocol';
  import { ApiError, hub } from '../lib/hub.svelte';
  import { RemoteInput } from '../lib/input.svelte';
  import CursorView from './CursorView.svelte';
  import Keyboard from './Keyboard.svelte';

  let { ws, hubOnline, active }: { ws: WorkstationView; hubOnline: boolean; active: boolean } = $props();

  const caps = $derived(ws.capabilities);
  const online = $derived(hubOnline && ws.presence === 'online');
  const base = $derived(`/api/workstations/${encodeURIComponent(ws.info.id)}`);

  // ---------------------------------------------------------------- media
  let media = $state<MediaInfo | null>(null);
  let mediaError = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let volume = $state(50);
  let draggingVolume = false;

  async function loadMedia() {
    try {
      media = await hub.api<MediaInfo>(`${base}/media`);
      mediaError = null;
      if (!draggingVolume && media.volume != null) volume = media.volume;
    } catch (e) {
      mediaError = e instanceof ApiError ? e.message : 'Couldn’t see what’s playing.';
    }
  }

  // Poll while this tab is showing and the app is in front.
  $effect(() => {
    if (!active || !online || !caps.media.read) return;
    loadMedia();
    const timer = setInterval(() => {
      if (document.visibilityState === 'visible') loadMedia();
    }, 2000);
    return () => clearInterval(timer);
  });

  async function control(c: Control) {
    notice = null;
    try {
      await hub.api(`${base}/control`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(c),
      });
      if (caps.media.read) setTimeout(loadMedia, 350);
    } catch (e) {
      notice = e instanceof ApiError ? e.message : 'That didn’t work.';
    }
  }

  let volumeTimer: ReturnType<typeof setTimeout> | null = null;
  function onVolume(final: boolean) {
    draggingVolume = !final;
    if (volumeTimer) clearTimeout(volumeTimer);
    // While dragging, send at most a few times a second; always send where it ends up.
    volumeTimer = setTimeout(() => control({ action: 'set_volume', percent: Math.round(volume) }), final ? 0 : 150);
  }

  function clock(secs: number) {
    const m = Math.floor(secs / 60);
    return `${m}:${String(Math.floor(secs % 60)).padStart(2, '0')}`;
  }

  function seek(e: MouseEvent) {
    if (!caps.media.write || !media?.duration_secs) return;
    const bar = (e.currentTarget as HTMLElement).getBoundingClientRect();
    const secs = Math.round((Math.min(Math.max(e.clientX - bar.left, 0), bar.width) / bar.width) * media.duration_secs);
    control({ action: 'media_seek', secs });
  }

  // ---------------------------------------------------------------- mouse and keyboard
  // svelte-ignore state_referenced_locally
  const input = new RemoteInput(ws.info.id);
  onDestroy(() => input.close());

  $effect(() => {
    if (active && online && caps.input.write) input.open();
    else input.close();
  });

  // Pointer speed: how far the pointer goes for a slow finger. Faster swipes go further still
  // (acceleration), so you can cross the screen in one flick and still hit small targets.
  const SPEEDS = [
    ['Slow', 1],
    ['Normal', 1.6],
    ['Fast', 2.4],
  ] as const;
  const SPEED_KEY = 'wsm.pointerSpeed.v2';
  let speed = $state(Number(readStored(SPEED_KEY)) || 1.6);

  /** localStorage can throw (private mode, blocked site data): treat that as "nothing saved". */
  function readStored(key: string): string | null {
    try {
      return localStorage.getItem(key);
    } catch {
      return null;
    }
  }
  function setSpeed(v: number) {
    speed = v;
    try {
      localStorage.setItem(SPEED_KEY, String(v));
    } catch {
      // Private mode: the speed just isn't remembered.
    }
  }

  /** Gain for a finger moving at `v` px/ms: under 1× when slow (precise), up to ~4.5× when fast. */
  function gain(v: number) {
    return 0.45 + Math.min(4, 1.4 * Math.pow(v, 1.25));
  }

  /** Finger travel (px) per scroll notch, before acceleration. */
  const SCROLL_STEP = 24;
  /** Change in finger spread (px) per zoom step. */
  const ZOOM_STEP = 45;
  const TAP_MS = 300;
  const TAP_SLOP = 12;
  /** How quickly a flick's scrolling slows down, per frame. */
  const FRICTION = 0.93;

  type Finger = { x: number; y: number; t: number };
  const fingers = new Map<number, Finger>();
  let travelled = 0;
  let mostFingers = 0;
  let downAt = 0;
  let remX = 0;
  let remY = 0;
  // Two-finger gestures decide once whether they're a scroll or a pinch.
  let gesture: 'none' | 'scroll' | 'zoom' = 'none';
  let lastSpread = 0;
  let lastCentre = { x: 0, y: 0, t: 0 };
  let decided = 0;
  let scrollAcc = { x: 0, y: 0 };
  let zoomAcc = 0;
  /** Scroll speed at the end of a two-finger drag (scaled px per ms), for momentum. */
  let fling = { x: 0, y: 0 };
  let momentum: ReturnType<typeof setTimeout> | 0 = 0;
  let holding = $state(false);

  function stopMomentum() {
    if (momentum) clearTimeout(momentum);
    momentum = 0;
  }

  function centre() {
    const all = [...fingers.values()];
    return { x: all.reduce((a, f) => a + f.x, 0) / all.length, y: all.reduce((a, f) => a + f.y, 0) / all.length };
  }

  function spread() {
    const [a, b] = [...fingers.values()];
    return a && b ? Math.hypot(a.x - b.x, a.y - b.y) : 0;
  }

  /** Send whole scroll notches from the accumulated (accelerated) finger travel. */
  function scrollBy(dx: number, dy: number) {
    scrollAcc.x += dx;
    scrollAcc.y += dy;
    const nx = Math.trunc(scrollAcc.x / SCROLL_STEP);
    const ny = Math.trunc(scrollAcc.y / SCROLL_STEP);
    if (nx || ny) {
      scrollAcc.x -= nx * SCROLL_STEP;
      scrollAcc.y -= ny * SCROLL_STEP;
      // Like a laptop trackpad: drag up to move down the page.
      input.send({ type: 'scroll', dx: -nx, dy: -ny });
    }
  }

  function padDown(e: PointerEvent) {
    try {
      // Keep getting this finger's moves even if it slides off the pad.
      (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
    } catch {
      // Some browsers refuse for pointers they don't track; the gesture still works.
    }
    stopMomentum();
    if (fingers.size === 0) {
      travelled = 0;
      mostFingers = 0;
      downAt = performance.now();
      remX = remY = 0;
    }
    fingers.set(e.pointerId, { x: e.clientX, y: e.clientY, t: e.timeStamp });
    mostFingers = Math.max(mostFingers, fingers.size);
    if (fingers.size === 2) {
      gesture = 'none';
      decided = 0;
      lastSpread = spread();
      const c = centre();
      lastCentre = { ...c, t: e.timeStamp };
      scrollAcc = { x: 0, y: 0 };
      zoomAcc = 0;
      fling = { x: 0, y: 0 };
    }
  }

  function padMove(e: PointerEvent) {
    const f = fingers.get(e.pointerId);
    if (!f) return;
    const dx = e.clientX - f.x;
    const dy = e.clientY - f.y;
    // Touch events come about once a frame; a smaller gap is two reports at once, not a fast finger.
    const dt = Math.max(8, e.timeStamp - f.t);
    f.x = e.clientX;
    f.y = e.clientY;
    f.t = e.timeStamp;
    travelled += Math.abs(dx) + Math.abs(dy);

    if (mostFingers === 1) {
      const g = speed * gain(Math.hypot(dx, dy) / dt);
      remX += dx * g;
      remY += dy * g;
      const ix = Math.trunc(remX);
      const iy = Math.trunc(remY);
      if (ix || iy) {
        remX -= ix;
        remY -= iy;
        input.send({ type: 'move_rel', dx: ix, dy: iy });
      }
      return;
    }
    if (fingers.size !== 2) return;

    const c = centre();
    const s = spread();
    // Both fingers report each frame: measure speed over at least a frame, not between the two reports.
    const cdt = Math.max(16, e.timeStamp - lastCentre.t);
    const cdx = c.x - lastCentre.x;
    const cdy = c.y - lastCentre.y;
    const ds = s - lastSpread;
    lastCentre = { ...c, t: e.timeStamp };
    lastSpread = s;

    if (gesture === 'none') {
      // Decide after a little movement: fingers moving apart/together = zoom, together = scroll.
      decided += Math.abs(cdx) + Math.abs(cdy) + Math.abs(ds);
      zoomAcc += ds;
      scrollAcc.x += cdx;
      scrollAcc.y += cdy;
      if (decided < 14) return;
      gesture = Math.abs(zoomAcc) > Math.hypot(scrollAcc.x, scrollAcc.y) ? 'zoom' : 'scroll';
      scrollAcc = { x: 0, y: 0 };
      zoomAcc = 0;
      return;
    }

    if (gesture === 'zoom') {
      zoomAcc += ds;
      const steps = Math.trunc(zoomAcc / ZOOM_STEP);
      if (steps) {
        zoomAcc -= steps * ZOOM_STEP;
        input.send({ type: 'zoom', steps });
      }
      return;
    }

    // Scroll, accelerated like the pointer: quick swipes cover more of the page.
    const g = gain(Math.hypot(cdx, cdy) / cdt) * 1.3;
    scrollBy(cdx * g, cdy * g);
    // Smoothed speed for the fling after the fingers lift.
    fling = { x: fling.x * 0.6 + ((cdx * g) / cdt) * 0.4, y: fling.y * 0.6 + ((cdy * g) / cdt) * 0.4 };
  }

  function padUp(e: PointerEvent) {
    if (!fingers.delete(e.pointerId)) return;
    if (fingers.size > 0) return;
    if (performance.now() - downAt < TAP_MS && travelled < TAP_SLOP * mostFingers) {
      const button = mostFingers >= 3 ? 'middle' : mostFingers === 2 ? 'right' : 'left';
      input.send({ type: 'button', button, action: 'click' });
      return;
    }
    // Keep scrolling after a flick, slowing down, like a phone does.
    if (gesture === 'scroll' && Math.hypot(fling.x, fling.y) > 0.25) {
      let last = performance.now();
      const step = () => {
        const now = performance.now();
        const dt = Math.min(48, now - last);
        last = now;
        scrollBy(fling.x * dt, fling.y * dt);
        const decay = Math.pow(FRICTION, dt / 16);
        fling = { x: fling.x * decay, y: fling.y * decay };
        momentum = Math.hypot(fling.x, fling.y) > 0.05 ? setTimeout(step, 16) : 0;
      };
      momentum = setTimeout(step, 16);
    }
    gesture = 'none';
  }

  /** The agent lets go of a button after 5 idle seconds (in case the phone vanished mid-drag). */
  const HOLD_KEEPALIVE_MS = 2000;

  function toggleHold() {
    holding = !holding;
    input.send({ type: 'button', button: 'left', action: holding ? 'down' : 'up' });
  }

  // While a drag is held, nudge the agent (a zero move) so it knows the phone is still there.
  $effect(() => {
    if (!holding) return;
    const timer = setInterval(() => input.send({ type: 'move_rel', dx: 0, dy: 0 }), HOLD_KEEPALIVE_MS);
    return () => clearInterval(timer);
  });

  // If the connection drops, the agent lets go of the button: show that instead of "Release".
  $effect(() => {
    if (holding && input.state !== 'ready') holding = false;
  });

  // iOS suspends the keepalive in the background, so the agent lets go after 5 s while the
  // socket may survive: let go ourselves when the app leaves the screen.
  $effect(() => {
    if (!holding) return;
    const onHide = () => {
      if (document.visibilityState !== 'hidden' || !holding) return;
      input.send({ type: 'button', button: 'left', action: 'up' });
      holding = false;
    };
    document.addEventListener('visibilitychange', onHide);
    return () => document.removeEventListener('visibilitychange', onHide);
  });

  onDestroy(stopMomentum);

  // ---------------------------------------------------------------- trackpad / keyboard carousel
  // One panel at a time, side by side: swipe sideways (anywhere but the trackpad itself, whose
  // drags move the pointer) or tap a tab to switch.
  const TAB_KEY = 'wsm.remoteTab';
  const TABS = ['Trackpad', 'Keyboard'];
  let tab = $state(Math.min(TABS.length - 1, Math.max(0, Number(readStored(TAB_KEY)) || 0)));
  /** Each panel's height: the carousel is as tall as the one showing, not the tallest. */
  let heights = $state<number[]>(TABS.map(() => 0));
  /** How far the strip is being dragged right now, in px (0 when not swiping). */
  let dragPx = $state(0);
  let swiping = $state(false);
  let swipe: { id: number; x: number; y: number; t: number } | null = null;
  /** A swipe that ends on a key or button mustn't also press it. */
  let noClickUntil = 0;
  let strip = $state<HTMLElement>();

  function showTab(i: number) {
    tab = i;
    try {
      localStorage.setItem(TAB_KEY, String(i));
    } catch {
      // Private mode: the tab just isn't remembered.
    }
  }

  /** Left and right arrows move between tabs, as for any tab list. */
  function tabKey(e: KeyboardEvent) {
    const next = e.key === 'ArrowRight' ? tab + 1 : e.key === 'ArrowLeft' ? tab - 1 : -1;
    if (next < 0 || next >= TABS.length) return;
    e.preventDefault();
    showTab(next);
    (e.currentTarget as HTMLElement).querySelectorAll<HTMLElement>('[role="tab"]')[next]?.focus();
  }

  function swipeDown(e: PointerEvent) {
    if (e.pointerType === 'mouse' || swipe) return;
    if ((e.target as Element).closest('.pad, input')) return;
    swipe = { id: e.pointerId, x: e.clientX, y: e.clientY, t: e.timeStamp };
  }

  function swipeMove(e: PointerEvent) {
    if (!swipe || e.pointerId !== swipe.id) return;
    const dx = e.clientX - swipe.x;
    const dy = e.clientY - swipe.y;
    if (!swiping) {
      // Mostly vertical: it's the page scrolling, not a swipe.
      if (Math.abs(dy) > 12 && Math.abs(dy) > Math.abs(dx)) {
        swipe = null;
        return;
      }
      if (Math.abs(dx) < 12) return;
      swiping = true;
    }
    // Drag freely towards the other panel; resist past either end.
    const pastEnd = (tab === 0 && dx > 0) || (tab === TABS.length - 1 && dx < 0);
    dragPx = pastEnd ? dx / 4 : dx;
  }

  function swipeEnd(e: PointerEvent) {
    if (!swipe || e.pointerId !== swipe.id) return;
    const started = swipe;
    swipe = null;
    if (!swiping) return;
    const width = strip?.clientWidth || window.innerWidth;
    const dx = e.clientX - started.x;
    const flick = Math.abs(dx) / Math.max(1, e.timeStamp - started.t) > 0.5;
    if (e.type === 'pointerup' && (Math.abs(dx) > width * 0.25 || flick)) {
      if (dx < 0 && tab < TABS.length - 1) showTab(tab + 1);
      else if (dx > 0 && tab > 0) showTab(tab - 1);
    }
    swiping = false;
    dragPx = 0;
    noClickUntil = performance.now() + 350;
  }

  function eatClickAfterSwipe(e: MouseEvent) {
    if (performance.now() < noClickUntil) {
      e.preventDefault();
      e.stopPropagation();
    }
  }
</script>

{#if !online}
  <p class="empty">The remote is available while the workstation is online.</p>
{:else}
  {#if caps.media.read || caps.media.write}
    <section class="panel">
      <h2>Media</h2>
      {#if caps.media.read}
        {#if mediaError}
          <p class="error">{mediaError}</p>
        {:else if media?.title}
          <div class="now">
            <strong>{media.title}</strong>
            <span class="muted">{[media.artist, media.app].filter(Boolean).join(' · ')}</span>
          </div>
          {#if media.duration_secs}
            <button class="bar" onclick={seek} disabled={!caps.media.write} aria-label="Seek">
              <span style:width="{Math.min(100, (100 * (media.position_secs ?? 0)) / media.duration_secs)}%"></span>
            </button>
            <div class="times muted"><span>{clock(media.position_secs ?? 0)}</span><span>{clock(media.duration_secs)}</span></div>
          {/if}
        {:else if media}
          <p class="muted">Nothing is playing{media.app ? ` in ${media.app}` : ''}.</p>
        {:else}
          <p class="muted">Looking…</p>
        {/if}
      {/if}

      {#if caps.media.write}
        <div class="transport">
          <button onclick={() => control({ action: 'media_previous' })} aria-label="Previous track">⏮</button>
          <button class="play" onclick={() => control({ action: 'media_play_pause' })} aria-label={media?.playing ? 'Pause' : 'Play'}>
            {media?.playing ? '⏸' : '▶'}
          </button>
          <button onclick={() => control({ action: 'media_next' })} aria-label="Next track">⏭</button>
        </div>
        <div class="volume">
          <button onclick={() => control({ action: 'toggle_mute' })} aria-label={media?.muted ? 'Unmute' : 'Mute'} aria-pressed={!!media?.muted}>
            {media?.muted ? '🔇' : '🔊'}
          </button>
          {#if caps.media.read}
            <input
              type="range"
              min="0"
              max="100"
              bind:value={volume}
              oninput={() => onVolume(false)}
              onchange={() => onVolume(true)}
              aria-label="Volume"
            />
            <span class="muted pct">{Math.round(volume)}%</span>
          {:else}
            <button onclick={() => control({ action: 'volume_down' })} aria-label="Volume down">Vol −</button>
            <button onclick={() => control({ action: 'volume_up' })} aria-label="Volume up">Vol +</button>
          {/if}
        </div>
      {/if}
      {#if notice}<p class="error">{notice}</p>{/if}
    </section>
  {/if}

  {#if caps.input.write}
    {#if caps.screen.read}
      <CursorView {ws} {active} />
    {:else}
      <p class="muted note">Turn on <b>Screen → Phone read</b> for {ws.info.name} to see a close-up around the pointer here.</p>
    {/if}

    <div class="tabs" role="tablist" aria-label="Trackpad or keyboard" tabindex="-1" onkeydown={tabKey}>
      {#each TABS as name, i (i)}
        <button role="tab" aria-selected={tab === i} tabindex={tab === i ? 0 : -1} class:on={tab === i} onclick={() => showTab(i)}>{name}</button>
      {/each}
    </div>

    <div class="viewport" style:height={heights[tab] ? `${heights[tab]}px` : undefined}>
      <div
        class="strip"
        class:dragging={swiping}
        bind:this={strip}
        style:transform="translateX(calc({-tab * 100}% + {dragPx}px))"
        onpointerdown={swipeDown}
        onpointermove={swipeMove}
        onpointerup={swipeEnd}
        onpointercancel={swipeEnd}
        onclickcapture={eatClickAfterSwipe}
        role="presentation"
      >
    <div class="slide" role="tabpanel" aria-label="Trackpad" inert={tab !== 0} bind:clientHeight={heights[0]}>
    <section class="panel">
      <div class="head">
        <h2>Trackpad</h2>
        <div class="seg" role="group" aria-label="Pointer speed">
          {#each SPEEDS as [label, v] (v)}
            <button class:on={speed === v} onclick={() => setSpeed(v)}>{label}</button>
          {/each}
        </div>
      </div>
      {#if input.error}<p class="error">{input.error}</p>{/if}
      <div
        class="pad"
        class:ready={input.state === 'ready'}
        role="application"
        aria-label="Trackpad: drag to move, tap to click, two fingers to scroll or pinch to zoom, two-finger tap to right-click, three-finger tap to middle-click"
        onpointerdown={padDown}
        onpointermove={padMove}
        onpointerup={padUp}
        onpointercancel={padUp}
      >
        <span>
          {input.state === 'ready'
            ? 'Drag to move · tap to click · two fingers to scroll · pinch to zoom · two-finger tap to right-click · three-finger tap to middle-click'
            : 'Connecting…'}
        </span>
      </div>
      <div class="buttons">
        <button onclick={() => input.send({ type: 'button', button: 'left', action: 'click' })}>Left</button>
        <button class:on={holding} onclick={toggleHold} aria-pressed={holding}>{holding ? 'Release' : 'Hold to drag'}</button>
        <button onclick={() => input.send({ type: 'button', button: 'right', action: 'click' })}>Right</button>
      </div>
      <div class="zoomrow" role="group" aria-label="Zoom">
        <button onclick={() => input.send({ type: 'zoom', steps: -1 })} aria-label="Zoom out">Zoom −</button>
        <button onclick={() => input.send({ type: 'zoom', steps: 1 })} aria-label="Zoom in">Zoom +</button>
      </div>
    </section>
    </div>

    <div class="slide" role="tabpanel" aria-label="Keyboard" inert={tab !== 1} bind:clientHeight={heights[1]}>
    <section class="panel">
      <h2>Keyboard</h2>
      <Keyboard {input} os={ws.info.os} />
    </section>
    </div>
      </div>
    </div>
  {/if}
{/if}

<style>
  .tabs {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 8px;
    margin-bottom: 12px;
  }
  .viewport {
    overflow: hidden;
    transition: height 0.28s cubic-bezier(0.2, 0, 0, 1);
  }
  .strip {
    display: flex;
    align-items: flex-start;
    transition: transform 0.28s cubic-bezier(0.2, 0, 0, 1);
    /* Sideways drags are ours (to swipe); up and down still scrolls the page. */
    touch-action: pan-y pinch-zoom;
  }
  .strip.dragging {
    transition: none;
  }
  .slide {
    flex: 0 0 100%;
    min-width: 0;
  }
  .strip :global(button) {
    touch-action: pan-y pinch-zoom;
  }
  @media (prefers-reduced-motion: reduce) {
    .strip,
    .viewport {
      transition: none;
    }
  }
  .note {
    margin: 0 0 12px;
  }
  .zoomrow {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 8px;
  }
  .panel {
    background: var(--glass);
    border: 1px solid var(--line);
    border-radius: var(--r-lg);
    padding: 14px 16px;
    margin-bottom: 12px;
    display: grid;
    gap: 10px;
  }
  h2 {
    font-size: 13px;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--muted);
    margin: 0;
    font-weight: 600;
  }
  .head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
  }
  button {
    font: inherit;
    font-size: 15px;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 10px 12px;
    touch-action: manipulation;
  }
  button:disabled {
    opacity: 1;
  }
  button.on {
    background: var(--accent-soft);
    border-color: var(--accent);
    color: var(--accent);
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
  .empty {
    color: var(--muted);
    text-align: center;
    padding: 32px 16px;
  }
  .now {
    display: grid;
    gap: 2px;
  }
  .now strong {
    font-size: 17px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .bar {
    display: block;
    width: 100%;
    height: 22px;
    padding: 8px 0;
    background: none;
    border: 0;
    border-radius: 0;
    position: relative;
  }
  .bar::before {
    content: '';
    position: absolute;
    left: 0;
    right: 0;
    top: 8px;
    height: 6px;
    border-radius: 3px;
    background: var(--surface-active);
  }
  .bar span {
    position: absolute;
    left: 0;
    top: 8px;
    height: 6px;
    border-radius: 3px;
    background: var(--accent);
  }
  .times {
    display: flex;
    justify-content: space-between;
    font-size: 12px;
    margin-top: -8px;
    font-variant-numeric: tabular-nums;
  }
  .transport {
    display: grid;
    grid-template-columns: 1fr 1.4fr 1fr;
    gap: 8px;
  }
  .transport button {
    font-size: 22px;
    padding: 12px;
  }
  .transport .play {
    background: var(--accent);
    border-color: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
  }
  .volume {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .volume input {
    flex: 1;
    min-width: 0;
    accent-color: var(--accent);
    height: 28px;
  }
  .pct {
    width: 42px;
    text-align: right;
    font-variant-numeric: tabular-nums;
  }
  .seg {
    display: flex;
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 2px;
  }
  .seg button {
    border: 0;
    background: none;
    padding: 5px 10px;
    font-size: 13px;
    color: var(--muted);
    border-radius: var(--r-sm);
  }
  .seg button.on {
    background: var(--surface-active);
    color: var(--text);
  }
  .pad {
    height: min(46vh, 300px);
    border: 1px dashed var(--border);
    border-radius: var(--r-md);
    background: var(--bg);
    display: grid;
    place-items: center;
    text-align: center;
    padding: 16px;
    touch-action: none;
    user-select: none;
    -webkit-user-select: none;
    -webkit-touch-callout: none;
    opacity: 0.6;
  }
  .pad.ready {
    opacity: 1;
    border-style: solid;
  }
  .pad span {
    color: var(--muted);
    font-size: 13px;
    max-width: 240px;
    pointer-events: none;
  }
  .buttons {
    display: grid;
    grid-template-columns: 1fr 1.2fr 1fr;
    gap: 8px;
  }
</style>
