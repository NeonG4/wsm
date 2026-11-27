<script lang="ts">
  import { onMount } from 'svelte';
  import type { LaunchableApp, WorkstationView } from '../lib/protocol';
  import { ApiError, hub } from '../lib/hub.svelte';

  let { ws }: { ws: WorkstationView } = $props();

  const MAX_RECENT = 6;
  const MAX_LISTED = 40;
  // svelte-ignore state_referenced_locally
  const recentKey = `wsm.recentApps.${ws.info.id}`;

  let apps = $state<LaunchableApp[] | null>(null);
  let error = $state<string | null>(null);
  let query = $state('');
  let busy = $state<string | null>(null);
  let notice = $state<{ text: string; error: boolean } | null>(null);
  let recent = $state<string[]>(readRecent());

  function readRecent(): string[] {
    try {
      return JSON.parse(localStorage.getItem(recentKey) ?? '[]');
    } catch {
      return [];
    }
  }

  function remember(id: string) {
    recent = [id, ...recent.filter((r) => r !== id)].slice(0, MAX_RECENT);
    try {
      localStorage.setItem(recentKey, JSON.stringify(recent));
    } catch {
      // per-device convenience only
    }
  }

  const base = $derived(`/api/workstations/${encodeURIComponent(ws.info.id)}/apps`);

  async function load() {
    error = null;
    try {
      apps = await hub.api<LaunchableApp[]>(base);
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t load the app list.';
    }
  }

  onMount(load);

  const recentApps = $derived(
    apps ? recent.map((id) => apps!.find((a) => a.id === id)).filter((a): a is LaunchableApp => !!a) : [],
  );
  const matches = $derived.by(() => {
    if (!apps) return [];
    const q = query.trim().toLowerCase();
    const list = q ? apps.filter((a) => a.name.toLowerCase().includes(q)) : apps;
    return list.slice(0, MAX_LISTED);
  });

  async function open(app: LaunchableApp) {
    busy = app.id;
    notice = null;
    try {
      await hub.api(`${base}/launch`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ id: app.id }),
      });
      remember(app.id);
      notice = { text: `Opened ${app.name} on ${ws.info.name}.`, error: false };
    } catch (e) {
      notice = { text: e instanceof ApiError ? e.message : `Couldn’t open ${app.name}.`, error: true };
    } finally {
      busy = null;
    }
  }
</script>

<section class="panel">
  <h2>Open an app</h2>

  {#if notice}
    <p class="notice" class:error={notice.error} role="status">{notice.text}</p>
  {/if}

  {#if error}
    <p class="error">{error} <button class="link" onclick={load}>Try again</button></p>
  {:else if apps === null}
    <p class="muted">Loading {ws.info.name}'s apps…</p>
  {:else}
    {#if recentApps.length && !query}
      <div class="chips" aria-label="Recently opened">
        {#each recentApps as app (app.id)}
          <button class="chip" disabled={busy !== null} onclick={() => open(app)}>{app.name}</button>
        {/each}
      </div>
    {/if}

    <input
      type="search"
      bind:value={query}
      placeholder="Search {apps.length} apps"
      autocapitalize="off"
      autocorrect="off"
      spellcheck="false"
    />

    {#if matches.length === 0}
      <p class="muted">No app matches “{query}”.</p>
    {:else}
      <ul>
        {#each matches as app (app.id)}
          <li>
            <button disabled={busy !== null} onclick={() => open(app)}>
              <span>{app.name}</span>
              <span class="go">{busy === app.id ? 'Opening…' : 'Open'}</span>
            </button>
          </li>
        {/each}
      </ul>
      {#if !query && apps.length > MAX_LISTED}
        <p class="muted small">Showing {MAX_LISTED} of {apps.length}. Search to find the rest.</p>
      {/if}
    {/if}
  {/if}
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
  h2 {
    font-size: 13px;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--muted);
    margin: 0;
    font-weight: 600;
  }
  input {
    font: inherit;
    font-size: 16px;
    color: var(--text);
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 10px 12px;
    width: 100%;
  }
  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .chip {
    font: inherit;
    font-size: 14px;
    color: var(--text);
    background: var(--accent-soft);
    border: 1px solid color-mix(in srgb, var(--accent) 40%, transparent);
    border-radius: 999px;
    padding: 6px 12px;
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    overflow: hidden;
  }
  li + li {
    border-top: 1px solid var(--border);
  }
  li button {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 12px;
    width: 100%;
    font: inherit;
    font-size: 15px;
    color: var(--text);
    background: none;
    border: 0;
    padding: 11px 12px;
    text-align: left;
  }
  li button span:first-child {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .go {
    color: var(--accent);
    font-size: 14px;
    flex-shrink: 0;
  }
  button:disabled {
    opacity: 0.6;
  }
  .muted {
    color: var(--muted);
    font-size: 14px;
    margin: 0;
  }
  .small {
    font-size: 13px;
  }
  .error {
    color: var(--bad);
    font-size: 14px;
    margin: 0;
  }
  .link {
    font: inherit;
    color: var(--accent);
    background: none;
    border: 0;
    padding: 0;
    text-decoration: underline;
  }
  .notice {
    font-size: 14px;
    background: var(--accent-soft);
    border-radius: var(--r-md);
    padding: 8px 12px;
    margin: 0;
  }
  .notice.error {
    background: color-mix(in srgb, var(--bad) 15%, var(--bg));
    color: var(--bad);
  }
</style>
