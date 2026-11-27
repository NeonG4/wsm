<script lang="ts">
  import { onDestroy, untrack } from 'svelte';
  import type { HudState, WorkstationView } from '../lib/protocol';
  import { ApiError, hub } from '../lib/hub.svelte';

  let { ws, hubOnline, active }: { ws: WorkstationView; hubOnline: boolean; active: boolean } = $props();

  type Source = 'screen' | 'camera';
  /** Minimum time between live frames, per source. */
  const FRAME_MS: Record<Source, number> = { screen: 1000, camera: 500 };

  const sources = $derived(
    (
      [
        ['screen', 'Screen', ws.capabilities.screen.read],
        ['camera', 'Camera', ws.capabilities.camera.read],
      ] as const
    ).filter(([, , on]) => on),
  );
  let chosen = $state<Source>('screen');
  const source = $derived(sources.some(([s]) => s === chosen) ? chosen : sources[0]?.[0]);

  let url = $state<string | null>(null);
  let size = $state<string | null>(null);
  let takenAt = $state<number | null>(null);
  let error = $state<string | null>(null);
  let busy = $state(false);
  let live = $state(false);
  let fullscreen = $state(false);

  const online = $derived(hubOnline && ws.presence === 'online');

  // Claude's HUD on this screen: the phone can turn it off (and back on).
  const hudAllowed = $derived(!!ws.capabilities.hud?.write);
  let hud = $state<HudState | null>(null);
  let hudBusy = $state(false);
  let hudError = $state<string | null>(null);
  const hudPath = $derived(`/api/workstations/${encodeURIComponent(ws.info.id)}/hud`);

  async function loadHud() {
    try {
      hud = await hub.api<HudState>(hudPath);
      hudError = null;
    } catch (e) {
      hud = null;
      hudError = e instanceof ApiError ? e.message : null;
    }
  }

  async function setHud(on: boolean) {
    hudBusy = true;
    try {
      hud = await hub.api<HudState>(hudPath, { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ on }) });
      hudError = null;
    } catch (e) {
      hudError = e instanceof ApiError ? e.message : 'Couldn’t change the HUD.';
    } finally {
      hudBusy = false;
    }
  }

  // Look when the tab opens, and now and then while it's showing (Claude may start or stop).
  $effect(() => {
    if (!active || !online || !hudAllowed) return;
    loadHud();
    const timer = setInterval(() => document.visibilityState === 'visible' && loadHud(), 15_000);
    return () => clearInterval(timer);
  });

  function maxWidth(s: Source) {
    // Screens get more pixels so text is readable when zoomed; cameras need far fewer.
    const device = Math.round(window.innerWidth * (window.devicePixelRatio || 1));
    return s === 'screen' ? Math.min(2560, Math.max(1280, device * 2)) : Math.min(1280, Math.max(640, device));
  }

  async function grab() {
    if (!source) return;
    busy = true;
    try {
      const { blob, headers } = await hub.blob(
        `/api/workstations/${encodeURIComponent(ws.info.id)}/capture/${source}?max_width=${maxWidth(source)}`,
      );
      const next = URL.createObjectURL(blob);
      if (url) URL.revokeObjectURL(url);
      url = next;
      size = headers.get('x-image-size');
      takenAt = Date.now();
      error = null;
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t get a picture.';
      live = false;
    } finally {
      busy = false;
    }
  }

  // Live loop: runs only while the tab is showing, the app is in front, and Live is on.
  $effect(() => {
    if (!live || !active || !online || !source) return;
    let stopped = false;
    const run = async () => {
      while (!stopped) {
        if (document.visibilityState !== 'visible') {
          await new Promise((r) => setTimeout(r, 500));
          continue;
        }
        const started = Date.now();
        await grab();
        if (!live) break;
        await new Promise((r) => setTimeout(r, Math.max(0, FRAME_MS[source] - (Date.now() - started))));
      }
    };
    run();
    return () => {
      stopped = true;
    };
  });

  // Switching source clears the old picture. (Only `source` is a dependency: reading `url`
  // here untracked keeps new frames from re-triggering this and wiping themselves.)
  $effect(() => {
    void source;
    untrack(() => {
      live = false;
      if (url) URL.revokeObjectURL(url);
      url = null;
      size = null;
      error = null;
    });
  });

  onDestroy(() => {
    if (url) URL.revokeObjectURL(url);
  });
</script>

{#if !online}
  <p class="empty">The view is available while the workstation is online.</p>
{:else}
  {#if sources.length > 1}
    <div class="seg" role="tablist">
      {#each sources as [id, label] (id)}
        <button role="tab" aria-selected={source === id} class:on={source === id} onclick={() => (chosen = id)}>{label}</button>
      {/each}
    </div>
  {/if}

  {#if hudAllowed && (hud || hudError)}
    <label class="hud">
      <span class="text">
        <span class="title">Claude’s HUD on this screen</span>
        <span class="sub">
          {#if hudError}{hudError}
          {:else if hud?.off}Off: nothing on this screen, and messages use the normal pop-up.
          {:else if hud?.working}Claude is working{hud.status ? `: ${hud.status}` : ''}.
          {:else if hud?.visible}On: Claude’s notes stay on screen, and it lights up while Claude works. Messages show on it.
          {:else}On, but not showing (needs Windows and the tray icon).{/if}
        </span>
      </span>
      <input
        type="checkbox"
        role="switch"
        checked={!!hud && !hud.off}
        disabled={!hud || hudBusy}
        onchange={(e) => setHud((e.target as HTMLInputElement).checked)}
      />
    </label>
  {/if}

  <div class="actions">
    <button class="primary" disabled={busy || live} onclick={grab}>{busy && !live ? 'Taking…' : 'Take a picture'}</button>
    <button class:on={live} onclick={() => (live = !live)} aria-pressed={live}>
      {#if live}<span class="rec"></span>Live{:else}Go live{/if}
    </button>
  </div>

  {#if error}
    <p class="error">{error}</p>
  {/if}

  {#if url}
    <button class="frame" onclick={() => (fullscreen = true)} aria-label="Show full screen">
      <img src={url} alt="{source} of {ws.info.name}" />
    </button>
    <p class="meta">
      {size ?? ''}{#if takenAt} · {new Date(takenAt).toLocaleTimeString()}{/if}
      {#if source === 'camera'} · the camera light is on while you watch{/if}
    </p>
  {:else if !error}
    <p class="empty">
      {source === 'camera' ? 'Take a picture or go live to see through the webcam.' : 'Take a picture or go live to see the screen.'}
    </p>
  {/if}
{/if}

{#if fullscreen && url}
  <div class="full" role="dialog" aria-modal="true" aria-label="Full screen view">
    <img src={url} alt="{source} of {ws.info.name}, full screen" />
    <button class="close" onclick={() => (fullscreen = false)}>Done</button>
  </div>
{/if}

<style>
  .hud {
    display: flex;
    align-items: center;
    gap: 12px;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 10px 12px;
    margin-bottom: 10px;
  }
  .hud .text {
    flex: 1;
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .hud .title {
    font-size: 15px;
    color: var(--text);
  }
  .hud .sub {
    font-size: 13px;
    color: var(--muted);
  }
  .seg {
    display: flex;
    gap: 4px;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 3px;
    margin-bottom: 10px;
  }
  .seg button {
    flex: 1;
    font: inherit;
    font-size: 14px;
    color: var(--muted);
    background: none;
    border: 0;
    border-radius: var(--r-sm);
    padding: 7px;
  }
  .seg button.on {
    background: var(--surface-active);
    color: var(--text);
  }
  .actions {
    display: flex;
    gap: 8px;
    margin-bottom: 10px;
  }
  .actions button {
    flex: 1;
    font: inherit;
    font-size: 15px;
    color: var(--text);
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 11px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 8px;
  }
  .actions .primary {
    background: var(--accent);
    border-color: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
    font-weight: 600;
  }
  .actions button.on {
    border-color: var(--bad);
    color: var(--bad);
  }
  .actions button:disabled {
    opacity: 0.6;
  }
  .rec {
    width: 9px;
    height: 9px;
    border-radius: 50%;
    background: var(--bad);
    animation: pulse 1.2s infinite;
  }
  @keyframes pulse {
    50% {
      opacity: 0.3;
    }
  }
  .frame {
    display: block;
    width: 100%;
    padding: 0;
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    overflow: hidden;
    background: #000;
  }
  .frame img {
    display: block;
    width: 100%;
    height: auto;
  }
  .meta {
    color: var(--muted);
    font-size: 13px;
    margin: 6px 0 0;
  }
  .error {
    color: var(--bad);
    font-size: 14px;
  }
  .empty {
    color: var(--muted);
    text-align: center;
    padding: 32px 16px;
  }
  .full {
    position: fixed;
    inset: 0;
    z-index: 30;
    background: #000;
    overflow: auto;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: env(safe-area-inset-top) 0 env(safe-area-inset-bottom);
  }
  .full img {
    max-width: none;
    width: 100%;
    height: auto;
    touch-action: pinch-zoom;
  }
  .close {
    position: fixed;
    top: calc(12px + env(safe-area-inset-top));
    right: 12px;
    font: inherit;
    font-weight: 600;
    color: #fff;
    background: rgba(0, 0, 0, 0.6);
    border: 1px solid rgba(255, 255, 255, 0.3);
    border-radius: 999px;
    padding: 8px 16px;
  }
</style>
