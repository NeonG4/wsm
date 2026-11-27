<script lang="ts">
  import type { DirListing, FileEntry, FolderSizes, WorkstationView } from '../lib/protocol';
  import { ApiError, hub } from '../lib/hub.svelte';
  import { bytes } from '../lib/format';
  import LogViewer from './LogViewer.svelte';

  let { ws, hubOnline }: { ws: WorkstationView; hubOnline: boolean } = $props();

  const MAX_UPLOAD = 25 * 1024 * 1024;

  let listing = $state<DirListing | null>(null);
  let error = $state<string | null>(null);
  let notice = $state<{ text: string; error: boolean } | null>(null);
  let busy = $state<string | null>(null);
  let showHidden = $state(false);
  let picker = $state<HTMLInputElement>();
  /** "What's using the space": sizes of this folder's contents. */
  let sizesOn = $state(false);
  let sizes = $state<FolderSizes | null>(null);
  let sizing = $state(false);
  let viewing = $state<string | null>(null);

  const TEXT = /\.(log|txt|out|err|json|jsonl|csv|tsv|md|ya?ml|toml|ini|conf|cfg|xml|html?|js|ts|rs|py|sh|ps1|env)$|^[^.]+$/i;

  async function loadSizes(path: string) {
    sizing = true;
    sizes = null;
    try {
      sizes = await hub.api<FolderSizes>(`${base}/sizes?path=${encodeURIComponent(path)}`);
    } catch (e) {
      notice = { text: e instanceof ApiError ? e.message : 'Couldn’t add up the sizes.', error: true };
      sizesOn = false;
    } finally {
      sizing = false;
    }
  }

  const online = $derived(hubOnline && ws.presence === 'online');
  const base = $derived(`/api/workstations/${encodeURIComponent(ws.info.id)}/files`);
  const crumbs = $derived(listing?.path ? listing.path.split('/') : []);
  const entries = $derived((listing?.entries ?? []).filter((e) => showHidden || !e.name.startsWith('.')));

  async function load(path: string) {
    error = null;
    try {
      listing = await hub.api<DirListing>(`${base}?path=${encodeURIComponent(path)}`);
      if (sizesOn) loadSizes(listing.path);
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t open that folder.';
    }
  }

  $effect(() => {
    if (online && !listing) load('');
  });

  function join(name: string) {
    return listing?.path ? `${listing.path}/${name}` : name;
  }

  async function download(entry: FileEntry) {
    const path = join(entry.name);
    busy = path;
    notice = null;
    try {
      const { blob } = await hub.blob(`${base}/download?path=${encodeURIComponent(path)}`);
      const file = new File([blob], entry.name, { type: blob.type || 'application/octet-stream' });
      // iPhone: the share sheet offers Save to Files / Photos / AirDrop.
      if (navigator.canShare?.({ files: [file] })) {
        await navigator.share({ files: [file] }).catch(() => {});
      } else {
        const url = URL.createObjectURL(file);
        const a = Object.assign(document.createElement('a'), { href: url, download: entry.name });
        a.click();
        setTimeout(() => URL.revokeObjectURL(url), 10_000);
      }
    } catch (e) {
      notice = { text: e instanceof ApiError ? e.message : 'Download failed.', error: true };
    } finally {
      busy = null;
    }
  }

  async function upload(files: FileList | null) {
    if (!files?.length || !listing) return;
    notice = null;
    const saved: string[] = [];
    for (const file of Array.from(files)) {
      if (file.size > MAX_UPLOAD) {
        notice = { text: `${file.name} is over 25 MB.`, error: true };
        continue;
      }
      busy = file.name;
      try {
        const res = await hub.api<{ saved_as: string }>(
          `${base}/upload?dir=${encodeURIComponent(listing.path)}&name=${encodeURIComponent(file.name)}`,
          { method: 'POST', headers: { 'Content-Type': 'application/octet-stream' }, body: file },
        );
        saved.push(res.saved_as);
      } catch (e) {
        notice = { text: e instanceof ApiError ? e.message : `Couldn’t upload ${file.name}.`, error: true };
      }
    }
    busy = null;
    if (picker) picker.value = '';
    if (saved.length) notice = { text: `Uploaded ${saved.join(', ')}.`, error: false };
    await load(listing.path);
  }

  function when(ms: number | null) {
    return ms ? new Date(ms).toLocaleDateString([], { month: 'short', day: 'numeric', year: 'numeric' }) : '';
  }
</script>

{#if !online}
  <p class="empty">Files are available while the workstation is online.</p>
{:else}
  <nav class="crumbs" aria-label="Folder">
    <button onclick={() => load('')}>Home</button>
    {#each crumbs as part, i (i)}
      <span>/</span>
      <button onclick={() => load(crumbs.slice(0, i + 1).join('/'))}>{part}</button>
    {/each}
  </nav>

  <div class="bar">
    {#if ws.capabilities.files.write}
      <button class="primary" disabled={busy !== null || !listing} onclick={() => picker?.click()}>Upload here</button>
    {/if}
    <button
      class:active={sizesOn}
      disabled={!listing || sizing}
      onclick={() => {
        sizesOn = !sizesOn;
        if (sizesOn && listing) loadSizes(listing.path);
      }}>{sizing ? 'Adding up…' : 'Sizes'}</button
    >
    <label class="hidden-toggle"><input type="checkbox" bind:checked={showHidden} /> Show hidden</label>
    <input bind:this={picker} type="file" multiple hidden onchange={(e) => upload(e.currentTarget.files)} />
  </div>

  {#if notice}<p class="notice" class:error={notice.error}>{notice.text}</p>{/if}
  {#if error}<p class="error">{error}</p>{/if}
  {#if busy}<p class="muted">Working on {busy}…</p>{/if}

  {#if sizesOn && sizes}
    <p class="muted">
      {bytes(sizes.total_bytes)} in all{sizes.partial ? ' (at least: it was too big to add up completely)' : ''}. Biggest first:
    </p>
    <ul>
      {#each sizes.entries.filter((e) => showHidden || !e.name.startsWith('.')) as e (e.name)}
        <li>
          <button disabled={busy !== null || !e.is_dir} onclick={() => load(join(e.name))}>
            <span class="icon" aria-hidden="true">{e.is_dir ? '📁' : '📄'}</span>
            <span class="name">{e.name}</span>
            <span class="meta">{bytes(e.bytes)}</span>
            <span class="bar-fill" style:width="{sizes.total_bytes ? (100 * e.bytes) / sizes.total_bytes : 0}%"></span>
          </button>
        </li>
      {/each}
    </ul>
  {:else if listing}
    {#if entries.length === 0}
      <p class="empty">This folder is empty.</p>
    {:else}
      <ul>
        {#each entries as entry (entry.name)}
          <li>
            <button
              disabled={busy !== null}
              onclick={() => (entry.is_dir ? load(join(entry.name)) : download(entry))}
            >
              <span class="icon" aria-hidden="true">{entry.is_dir ? '📁' : '📄'}</span>
              <span class="name">{entry.name}</span>
              <span class="meta">{entry.is_dir ? '' : bytes(entry.size)} {when(entry.modified_ms)}</span>
            </button>
            {#if !entry.is_dir && TEXT.test(entry.name)}
              <button class="view" aria-label="View {entry.name}" onclick={() => (viewing = join(entry.name))}>View</button>
            {/if}
          </li>
        {/each}
      </ul>
    {/if}
  {/if}
{/if}

{#if viewing}
  <LogViewer {ws} path={viewing} onclose={() => (viewing = null)} />
{/if}

<style>
  li {
    display: flex;
    align-items: stretch;
    gap: 6px;
  }
  li > button:first-child {
    flex: 1;
    min-width: 0;
    position: relative;
  }
  li button.view {
    width: auto;
    flex: 0 0 auto;
    font-size: 13px;
    color: var(--accent);
    padding: 0 12px;
  }
  .bar > button:not(.primary) {
    font: inherit;
    font-size: 14px;
    color: var(--text);
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 9px 12px;
  }
  .bar-fill {
    position: absolute;
    left: 0;
    bottom: 0;
    height: 2px;
    background: var(--accent);
    opacity: 0.6;
  }
  .bar button.active {
    background: var(--accent-soft);
    color: var(--accent);
  }
  .crumbs {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 4px;
    font-size: 14px;
    margin-bottom: 10px;
  }
  .crumbs button {
    font: inherit;
    color: var(--accent);
    background: none;
    border: 0;
    padding: 2px 4px;
  }
  .crumbs span {
    color: var(--muted);
  }
  .bar {
    display: flex;
    align-items: center;
    gap: 12px;
    margin-bottom: 10px;
  }
  .bar .primary {
    font: inherit;
    font-weight: 600;
    background: var(--accent);
    border: 0;
    border-radius: var(--r-md);
    color: #0b1220;
    box-shadow: var(--glow);
    padding: 10px 14px;
  }
  .hidden-toggle {
    font-size: 14px;
    color: var(--muted);
    display: flex;
    align-items: center;
    gap: 6px;
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    overflow: hidden;
  }
  li + li {
    border-top: 1px solid var(--border);
  }
  li button {
    display: flex;
    align-items: center;
    gap: 10px;
    width: 100%;
    font: inherit;
    color: inherit;
    background: none;
    border: 0;
    padding: 11px 14px;
    text-align: left;
  }
  .name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .meta {
    color: var(--muted);
    font-size: 12px;
    flex-shrink: 0;
  }
  button:disabled {
    opacity: 0.6;
  }
  .muted {
    color: var(--muted);
    font-size: 14px;
  }
  .empty {
    color: var(--muted);
    text-align: center;
    padding: 32px 16px;
  }
  .error {
    color: var(--bad);
    font-size: 14px;
  }
  .notice {
    font-size: 14px;
    background: var(--accent-soft);
    border-radius: var(--r-md);
    padding: 8px 12px;
  }
  .notice.error {
    background: color-mix(in srgb, var(--bad) 15%, var(--bg));
    color: var(--bad);
  }
</style>
