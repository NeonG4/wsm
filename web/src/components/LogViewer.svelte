<script lang="ts">
  import { onMount, tick } from 'svelte';
  import { ApiError, hub } from '../lib/hub.svelte';
  import type { FileTail, WorkstationView } from '../lib/protocol';

  /** The end of a text file, following it as it grows (like `tail -f`). */
  let { ws, path, onclose }: { ws: WorkstationView; path: string; onclose: () => void } = $props();

  const KEEP = 200_000;
  let text = $state('');
  let offset = $state<number | null>(null);
  let follow = $state(true);
  let filter = $state('');
  let error = $state<string | null>(null);
  let box = $state<HTMLPreElement | null>(null);

  const url = $derived(`/api/workstations/${encodeURIComponent(ws.info.id)}/files/tail?path=${encodeURIComponent(path)}`);
  const shown = $derived.by(() => {
    const f = filter.trim().toLowerCase();
    return f ? text.split('\n').filter((l) => l.toLowerCase().includes(f)).join('\n') : text;
  });

  async function fetchMore() {
    try {
      const t = await hub.api<FileTail>(offset == null ? url : `${url}&from=${offset}`);
      const atEnd = !box || box.scrollHeight - box.scrollTop - box.clientHeight < 40;
      text = t.reset || offset == null ? t.text : text + t.text;
      if (text.length > KEEP) text = text.slice(text.length - KEEP);
      offset = t.offset;
      error = null;
      if (atEnd) {
        await tick();
        box?.scrollTo({ top: box.scrollHeight });
      }
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t read the file.';
    }
  }

  onMount(() => {
    fetchMore();
    const timer = setInterval(() => follow && document.visibilityState === 'visible' && fetchMore(), 2000);
    return () => clearInterval(timer);
  });
</script>

<div class="viewer" role="dialog" aria-modal="true" aria-label="Viewing {path}">
  <div class="top">
    <button class="close" onclick={onclose}>‹ Back</button>
    <span class="name">{path.split('/').pop()}</span>
    <label class="follow"><input type="checkbox" bind:checked={follow} /> Follow</label>
  </div>
  <input class="filter" bind:value={filter} placeholder="Only lines containing…" autocapitalize="off" autocorrect="off" spellcheck="false" />
  {#if error}<p class="error">{error}</p>{/if}
  <pre bind:this={box}>{shown || (offset == null ? 'Loading…' : '(empty)')}</pre>
</div>

<style>
  .viewer {
    position: fixed;
    inset: 0;
    z-index: 30;
    background: var(--bg);
    display: flex;
    flex-direction: column;
    padding: calc(8px + env(safe-area-inset-top)) 12px calc(8px + env(safe-area-inset-bottom));
    gap: 8px;
  }
  .top {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .close {
    font: inherit;
    font-size: 17px;
    color: var(--accent);
    background: none;
    border: 0;
    padding: 4px 0;
  }
  .name {
    flex: 1;
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .follow {
    font-size: 14px;
    color: var(--muted);
    display: flex;
    align-items: center;
    gap: 4px;
  }
  .filter {
    font: inherit;
    font-size: 16px;
    color: var(--text);
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    padding: 8px 10px;
  }
  pre {
    flex: 1;
    margin: 0;
    overflow: auto;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 10px;
    font-size: 12px;
    line-height: 1.45;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .error {
    color: var(--bad);
    margin: 0;
  }
</style>
