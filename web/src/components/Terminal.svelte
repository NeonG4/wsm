<script lang="ts">
  import { onMount } from 'svelte';
  import { Terminal } from '@xterm/xterm';
  import { FitAddon } from '@xterm/addon-fit';
  import '@xterm/xterm/css/xterm.css';
  import { hub } from '../lib/hub.svelte';
  import { faceIdPrompt } from '../lib/faceid.svelte';
  import { CLOSE_UNAUTHORIZED, type TermClient, type TermServer, type WorkstationView } from '../lib/protocol';

  let { ws, active }: { ws: WorkstationView; active: boolean } = $props();

  const FONT_KEY = 'wsm.term.fontSize';
  /** The session left running on this workstation, to come back to (the hub keeps it going). */
  const sessionKey = () => `wsm.term.session.${ws.info.id}`;
  const encoder = new TextEncoder();

  let container: HTMLDivElement;
  let keybar: HTMLDivElement;
  let phase = $state<'connecting' | 'open' | 'ended'>('connecting');
  let message = $state<string | null>(null);
  let ctrl = $state(false);
  let fontSize = $state(readFontSize());

  let term: Terminal | undefined;
  let fit: FitAddon | undefined;
  let socket: WebSocket | null = null;
  /** Reconnect attempts since the last good connection. */
  let retries = 0;
  let retryTimer = 0;

  function savedSession(): number | undefined {
    try {
      return Number(localStorage.getItem(sessionKey())) || undefined;
    } catch {
      return undefined;
    }
  }

  function saveSession(id: number | null) {
    try {
      if (id) localStorage.setItem(sessionKey(), String(id));
      else localStorage.removeItem(sessionKey());
    } catch {
      // per-device convenience only
    }
  }

  function readFontSize() {
    try {
      return Number(localStorage.getItem(FONT_KEY)) || 13;
    } catch {
      return 13;
    }
  }

  function sendJson(msg: TermClient) {
    if (socket?.readyState === WebSocket.OPEN) socket.send(JSON.stringify(msg));
  }

  function send(data: string) {
    if (phase === 'open' && socket?.readyState === WebSocket.OPEN) socket.send(encoder.encode(data));
  }

  function end(reason: string) {
    phase = 'ended';
    message = reason;
    const s = socket;
    socket = null;
    s?.close();
  }

  function connect() {
    if (!term || !fit) return;
    clearTimeout(retryTimer);
    message = null;
    phase = 'connecting';
    fit.fit();
    const resume = savedSession();
    const s = new WebSocket(`${hub.wsBase()}/ws/term/${encodeURIComponent(ws.info.id)}`);
    s.binaryType = 'arraybuffer';
    socket = s;
    s.onopen = () => {
      sendJson({ type: 'start', token: hub.settings.token ?? '', cols: term!.cols, rows: term!.rows, resume });
    };
    s.onmessage = (e) => {
      if (socket !== s) return;
      if (typeof e.data === 'string') {
        const m = JSON.parse(e.data) as TermServer;
        if (m.type === 'opened') {
          // A resumed session replays its recent output next; a new one starts blank.
          term!.reset();
          saveSession(m.session);
          retries = 0;
          phase = 'open';
          if (!document.hidden) term!.focus();
        } else if (m.type === 'exited') {
          saveSession(null);
          end(m.code === null || m.code === 0 ? 'The session ended.' : `The shell exited with code ${m.code}.`);
        } else if (m.message === 'FACE_ID_NEEDED') {
          end('Confirm with Face ID to open a terminal.');
          faceIdPrompt.request().then((ok) => ok && connect());
        } else {
          if (!m.message.includes('somewhere else')) saveSession(null);
          end(m.message);
        }
      } else {
        term!.write(new Uint8Array(e.data as ArrayBuffer));
      }
    };
    s.onclose = (e) => {
      if (socket !== s) return;
      if (e.code === CLOSE_UNAUTHORIZED) {
        hub.forget('This phone is no longer paired with the hub. Pair it again to continue.');
        return;
      }
      // The shell keeps running on the workstation: reconnect (now, or when the app is back).
      socket = null;
      if (document.hidden) {
        phase = 'connecting';
        return;
      }
      if (retries < 5) {
        phase = 'connecting';
        retryTimer = window.setTimeout(connect, Math.min(8000, 500 * 2 ** retries++));
        return;
      }
      end('Disconnected from the hub. Your session is still running.');
    };
  }

  /** Back in the app (or tab): pick the running session up again. */
  function onVisible() {
    if (document.hidden || socket || phase === 'ended') return;
    retries = 0;
    connect();
  }

  function endSession() {
    if (!confirm(`End this terminal session on ${ws.info.name}? Anything running in it stops.`)) return;
    sendJson({ type: 'close' });
    saveSession(null);
  }

  function newSession() {
    saveSession(null);
    term?.reset();
    connect();
  }

  /** Ctrl+letter → control character (Ctrl-C = \x03, Ctrl-D = \x04 …). */
  function withCtrl(d: string) {
    const c = d.toUpperCase().charCodeAt(0);
    if (c >= 64 && c <= 95) return String.fromCharCode(c - 64);
    if (d === ' ') return '\x00';
    return d;
  }

  function arrow(dir: 'A' | 'B' | 'C' | 'D') {
    // Full-screen programs (vim, less, top) switch to "application" cursor keys.
    send(term?.modes.applicationCursorKeysMode ? `\x1bO${dir}` : `\x1b[${dir}`);
  }

  async function paste() {
    try {
      const text = await navigator.clipboard.readText();
      if (text) send(text);
    } catch {
      message = 'Paste needs clipboard permission.';
    }
    term?.focus();
  }

  function zoom(delta: number) {
    fontSize = Math.min(24, Math.max(9, fontSize + delta));
    try {
      localStorage.setItem(FONT_KEY, String(fontSize));
    } catch {
      // per-device convenience only
    }
    if (term) {
      term.options.fontSize = fontSize;
      fit?.fit();
    }
  }

  // --- Touch scrolling ----------------------------------------------------------------------
  // xterm's own touch handling moves a line at a time with no momentum, and does nothing in
  // full-screen programs (Claude Code, vim, less). Swipes are handled here instead: the
  // scrollback scrolls directly, with momentum; a full-screen program gets wheel events, which
  // xterm turns into its mouse protocol or arrow keys, as with a real mouse.

  let scrolledUp = $state(false);
  let carry = 0; // pixels not yet a whole line
  let glide = 0; // animation frame of the momentum glide
  let touch: { y: number; x: number; startY: number; startX: number; t0: number; moved: boolean; samples: { t: number; y: number }[] } | null = null;

  function cellHeight() {
    return term && term.rows > 0 ? (container.clientHeight - 12) / term.rows : 16;
  }

  function updateScrolledUp() {
    const b = term?.buffer.active;
    scrolledUp = !!b && b.type === 'normal' && b.viewportY < b.baseY;
  }

  /** Scroll by `dy` pixels (positive: finger moved down, so back through older output). */
  function scrollBy(dy: number, x: number, y: number) {
    if (!term) return;
    const h = cellHeight();
    carry += dy;
    const lines = Math.trunc(carry / h);
    if (!lines) return;
    carry -= lines * h;
    if (term.buffer.active.type === 'normal') {
      term.scrollLines(-lines);
      updateScrolledUp();
    } else {
      // Full-screen program: one wheel event per line, where the finger is. In line units:
      // xterm damps small pixel deltas (meant for trackpads), which would swallow steps.
      const deltaY = -Math.sign(lines);
      for (let i = 0; i < Math.abs(lines); i++) {
        term.element?.dispatchEvent(
          new WheelEvent('wheel', { deltaY, deltaMode: WheelEvent.DOM_DELTA_LINE, clientX: x, clientY: y, bubbles: true, cancelable: true }),
        );
      }
    }
  }

  function stopGlide() {
    cancelAnimationFrame(glide);
    glide = 0;
  }

  function onTouchStart(e: TouchEvent) {
    stopGlide();
    if (e.touches.length !== 1) {
      touch = null;
      return;
    }
    const p = e.touches[0];
    touch = { y: p.clientY, x: p.clientX, startY: p.clientY, startX: p.clientX, t0: e.timeStamp, moved: false, samples: [{ t: e.timeStamp, y: p.clientY }] };
    carry = 0;
    // Keep xterm's own (line-at-a-time) touch scrolling out of it.
    e.stopPropagation();
  }

  function onTouchMove(e: TouchEvent) {
    if (!touch || e.touches.length !== 1) return;
    const p = e.touches[0];
    if (!touch.moved && Math.hypot(p.clientX - touch.startX, p.clientY - touch.startY) < 8) return;
    touch.moved = true;
    e.preventDefault(); // no page scrolling or rubber-banding
    e.stopPropagation();
    scrollBy(p.clientY - touch.y, p.clientX, p.clientY);
    touch.y = p.clientY;
    touch.x = p.clientX;
    touch.samples.push({ t: e.timeStamp, y: p.clientY });
    while (touch.samples.length > 2 && e.timeStamp - touch.samples[0].t > 100) touch.samples.shift();
  }

  function onTouchEnd(e: TouchEvent) {
    const t = touch;
    touch = null;
    if (!t) return;
    e.stopPropagation();
    if (!t.moved) {
      // A tap: bring up the keyboard (iOS only allows this inside the tap itself).
      if (e.timeStamp - t.t0 < 400) term?.focus();
      return;
    }
    // Keep going with the finger's speed, slowing down.
    const first = t.samples[0];
    const last = t.samples[t.samples.length - 1];
    let v = last.t > first.t ? (last.y - first.y) / (last.t - first.t) : 0; // px per ms
    if (Math.abs(v) < 0.15 || e.timeStamp - last.t > 80) return;
    let prev = performance.now();
    const step = (now: number) => {
      const dt = Math.min(48, now - prev);
      prev = now;
      scrollBy(v * dt, t.x, t.y);
      v *= Math.pow(0.95, dt / 16);
      glide = Math.abs(v) > 0.03 ? requestAnimationFrame(step) : 0;
    };
    glide = requestAnimationFrame(step);
  }

  function toLatest() {
    stopGlide();
    term?.scrollToBottom();
    updateScrolledUp();
  }

  /** Size the terminal to the space above the on-screen keyboard (iOS shrinks only the visual viewport). */
  function layout() {
    if (!container || !keybar) return;
    const viewport = window.visualViewport?.height ?? window.innerHeight;
    const top = container.getBoundingClientRect().top;
    const height = Math.max(160, viewport - top - keybar.offsetHeight - 12);
    container.style.height = `${height}px`;
    fit?.fit();
  }

  onMount(() => {
    term = new Terminal({
      fontSize,
      fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Consolas, monospace',
      cursorBlink: true,
      scrollback: 10000,
      macOptionIsMeta: true,
      theme: {
        background: '#03050a', foreground: '#d8f1ff', cursor: '#38e8ff', cursorAccent: '#03050a', selectionBackground: '#1d3a5c',
        black: '#0a1120', red: '#ff4f6e', green: '#2cf5a0', yellow: '#ffc23d', blue: '#4d8dff', magenta: '#b07cff', cyan: '#38e8ff', white: '#d8f1ff',
        brightBlack: '#4a5d7a', brightRed: '#ff7a92', brightGreen: '#6dffc0', brightYellow: '#ffd978', brightBlue: '#7fb0ff', brightMagenta: '#cba6ff', brightCyan: '#7ff0ff', brightWhite: '#ffffff',
      },
    });
    fit = new FitAddon();
    term.loadAddon(fit);
    term.open(container);
    term.onData((d) => {
      if (ctrl && d.length === 1) {
        d = withCtrl(d);
        ctrl = false;
      }
      send(d);
    });
    term.onResize(({ cols, rows }) => sendJson({ type: 'resize', cols, rows }));
    term.onScroll(updateScrolledUp);
    term.onWriteParsed(updateScrolledUp);

    // Capture phase, so this runs before xterm's own touch handling (which it stops).
    const opts = { capture: true, passive: false } as const;
    container.addEventListener('touchstart', onTouchStart, opts);
    container.addEventListener('touchmove', onTouchMove, opts);
    container.addEventListener('touchend', onTouchEnd, opts);
    container.addEventListener('touchcancel', onTouchEnd, opts);

    const observer = new ResizeObserver(() => fit?.fit());
    observer.observe(container);
    window.visualViewport?.addEventListener('resize', layout);
    window.visualViewport?.addEventListener('scroll', layout);
    window.addEventListener('resize', layout);
    document.addEventListener('visibilitychange', onVisible);
    window.addEventListener('pageshow', onVisible);
    layout();
    connect();

    return () => {
      stopGlide();
      container.removeEventListener('touchstart', onTouchStart, opts);
      container.removeEventListener('touchmove', onTouchMove, opts);
      container.removeEventListener('touchend', onTouchEnd, opts);
      container.removeEventListener('touchcancel', onTouchEnd, opts);
      observer.disconnect();
      window.visualViewport?.removeEventListener('resize', layout);
      window.visualViewport?.removeEventListener('scroll', layout);
      window.removeEventListener('resize', layout);
      document.removeEventListener('visibilitychange', onVisible);
      window.removeEventListener('pageshow', onVisible);
      clearTimeout(retryTimer);
      // Only the connection closes: the session keeps running on the hub for when you're back.
      const s = socket;
      socket = null;
      s?.close();
      term?.dispose();
    };
  });

  // Re-fit when the tab becomes visible again (it's hidden, not destroyed, on other tabs).
  $effect(() => {
    if (active) requestAnimationFrame(layout);
  });

  // Keep keyboard focus in the terminal when tapping the key row.
  const keep = (e: PointerEvent) => e.preventDefault();
</script>

<div class="wrap">
  <div class="term" bind:this={container}></div>
  {#if scrolledUp && phase === 'open'}
    <button class="latest" onpointerdown={keep} onclick={toLatest}>↓ Latest</button>
  {/if}

  {#if phase !== 'open'}
    <div class="overlay" role="status">
      {#if phase === 'connecting'}
        <span>Connecting to {ws.info.name}…</span>
      {:else}
        <span>{message}</span>
        <div class="actions">
          {#if savedSession()}
            <button onclick={connect}>Reconnect</button>
          {/if}
          <button onclick={newSession}>New session</button>
        </div>
      {/if}
    </div>
  {:else if message}
    <p class="hint">{message}</p>
  {/if}

  <div class="keys" bind:this={keybar} aria-label="Extra keys">
    <button onpointerdown={keep} onclick={() => send('\x1b')}>Esc</button>
    <button onpointerdown={keep} onclick={() => send('\t')}>Tab</button>
    <button onpointerdown={keep} class:on={ctrl} aria-pressed={ctrl} onclick={() => (ctrl = !ctrl)}>Ctrl</button>
    <button onpointerdown={keep} onclick={() => send('\x03')} title="Interrupt (Ctrl-C)">^C</button>
    <button onpointerdown={keep} onclick={() => arrow('D')} aria-label="Left">←</button>
    <button onpointerdown={keep} onclick={() => arrow('B')} aria-label="Down">↓</button>
    <button onpointerdown={keep} onclick={() => arrow('A')} aria-label="Up">↑</button>
    <button onpointerdown={keep} onclick={() => arrow('C')} aria-label="Right">→</button>
    <button onpointerdown={keep} onclick={() => send('|')}>|</button>
    <button onpointerdown={keep} onclick={() => send('~')}>~</button>
    <button onpointerdown={keep} onclick={() => send('/')}>/</button>
    <button onpointerdown={keep} onclick={() => send('-')}>-</button>
    <button onpointerdown={keep} onclick={paste}>Paste</button>
    <button onpointerdown={keep} onclick={() => zoom(-1)} aria-label="Smaller text">A−</button>
    <button onpointerdown={keep} onclick={() => zoom(1)} aria-label="Larger text">A+</button>
    <button onpointerdown={keep} onclick={endSession} title="End the session (leaving the tab keeps it running)">End</button>
  </div>
</div>

<style>
  .wrap {
    position: relative;
  }
  .term {
    height: 60vh;
    background: #03050a;
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 6px;
    overflow: hidden;
    /* Swipes are handled in code: no page panning, zooming or rubber-banding over the terminal. */
    touch-action: none;
    overscroll-behavior: contain;
  }
  .latest {
    position: absolute;
    right: 14px;
    top: 10px;
    font: inherit;
    font-size: 13px;
    color: #0b1220;
    background: var(--accent);
    border: 0;
    border-radius: 999px;
    padding: 6px 12px;
    box-shadow: 0 2px 8px rgb(0 0 0 / 0.4);
    touch-action: manipulation;
  }
  .term :global(.xterm) {
    height: 100%;
  }
  /* iOS zooms the page when a field under 16px gets focus; xterm's hidden input is one. */
  .term :global(.xterm-helper-textarea) {
    font-size: 16px !important;
  }
  .overlay {
    position: absolute;
    inset: 0 0 auto 0;
    height: 160px;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 12px;
    text-align: center;
    padding: 16px;
    color: var(--muted);
    font-size: 14px;
  }
  .overlay .actions {
    display: flex;
    gap: 8px;
  }
  .overlay button {
    font: inherit;
    color: var(--accent);
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    padding: 8px 14px;
  }
  .hint {
    color: var(--muted);
    font-size: 13px;
    margin: 6px 0 0;
  }
  .keys {
    display: flex;
    gap: 6px;
    overflow-x: auto;
    padding: 8px 0 4px;
    scrollbar-width: none;
    -webkit-overflow-scrolling: touch;
  }
  .keys::-webkit-scrollbar {
    display: none;
  }
  .keys button {
    flex: 0 0 auto;
    min-width: 40px;
    font: inherit;
    font-size: 14px;
    color: var(--text);
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    padding: 8px 10px;
    font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
    touch-action: manipulation;
  }
  .keys button.on {
    background: var(--accent);
    border-color: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
  }
</style>
