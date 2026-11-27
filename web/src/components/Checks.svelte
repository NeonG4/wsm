<script lang="ts">
  import { onMount } from 'svelte';
  import { ApiError, hub } from '../lib/hub.svelte';
  import { ago } from '../lib/format';
  import type { CheckKind, NetCheck } from '../lib/protocol';

  /** Network checks the hub runs (a NAS, the router, a site): up or down, with a push on change. */
  let { now }: { now: number } = $props();

  let checks = $state<NetCheck[] | null>(null);
  let editing = $state(false);
  let adding = $state(false);
  let form = $state({ name: '', kind: 'http' as CheckKind, target: '', interval_secs: 60 });
  let error = $state<string | null>(null);

  async function load() {
    try {
      checks = await hub.api<NetCheck[]>('/api/checks');
    } catch {
      checks = null;
    }
  }

  onMount(() => {
    load();
    const t = setInterval(() => document.visibilityState === 'visible' && load(), 15000);
    return () => clearInterval(t);
  });

  const PLACEHOLDER: Record<CheckKind, string> = {
    http: 'https://nas.local:5001',
    tcp: 'nas.local:445',
    ping: 'router.lan or 192.168.1.1',
  };

  async function add() {
    error = null;
    try {
      await hub.api('/api/checks', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(form),
      });
      form = { name: '', kind: form.kind, target: '', interval_secs: 60 };
      adding = false;
      setTimeout(load, 1500);
      await load();
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t add it.';
    }
  }

  async function remove(c: NetCheck) {
    try {
      await hub.api(`/api/checks/${encodeURIComponent(c.id)}`, { method: 'DELETE' });
      await load();
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t remove it.';
    }
  }
</script>

{#if checks !== null && (checks.length > 0 || editing)}
  <section class="panel">
    <div class="head">
      <h2>Network</h2>
      <button class="link" onclick={() => ((editing = !editing), (adding = false))}>{editing ? 'Done' : 'Edit'}</button>
    </div>
    {#each checks as c (c.id)}
      <div class="row">
        <span class="dot {c.status.up === true ? 'online' : c.status.up === false ? 'lost' : 'unknown'}"></span>
        <span class="name">{c.name}</span>
        <span class="state">
          {#if c.status.up === true}
            {c.status.latency_ms != null ? `${c.status.latency_ms} ms` : 'up'}
          {:else if c.status.up === false}
            {c.status.detail ?? 'down'}{c.status.since_ms ? ` · ${ago(c.status.since_ms, now)}` : ''}
          {:else}
            checking…
          {/if}
        </span>
        {#if editing}<button class="x" aria-label="Remove {c.name}" onclick={() => remove(c)}>✕</button>{/if}
      </div>
    {/each}
    {#if editing}
      {#if adding}
        <div class="form">
          <input bind:value={form.name} placeholder="Name (NAS, Router…)" maxlength="40" />
          <select bind:value={form.kind}>
            <option value="http">Web page (HTTP)</option>
            <option value="tcp">Port (TCP)</option>
            <option value="ping">Ping</option>
          </select>
          <input bind:value={form.target} placeholder={PLACEHOLDER[form.kind]} autocapitalize="off" autocorrect="off" spellcheck="false" />
          <select bind:value={form.interval_secs}>
            <option value={30}>Every 30 seconds</option>
            <option value={60}>Every minute</option>
            <option value={300}>Every 5 minutes</option>
            <option value={900}>Every 15 minutes</option>
          </select>
          <div class="buttons">
            <button class="primary" onclick={add} disabled={!form.name.trim() || !form.target.trim()}>Add</button>
            <button onclick={() => (adding = false)}>Cancel</button>
          </div>
        </div>
      {:else}
        <button class="link" onclick={() => (adding = true)}>+ Add a check</button>
      {/if}
      <p class="muted">The hub checks these from {hub.workstations.find((w) => w.info.is_primary)?.info.name ?? 'its computer'} and notifies you when one goes down or comes back.</p>
    {/if}
    {#if error}<p class="error">{error}</p>{/if}
  </section>
{:else if checks !== null}
  <button class="add-first" onclick={() => ((editing = true), (adding = true))}>+ Watch a service on your network</button>
{/if}

<style>
  .panel {
    background: var(--glass);
    border: 1px solid var(--line);
    border-radius: var(--r-lg);
    padding: 12px 16px;
    margin-top: 12px;
    display: grid;
    gap: 8px;
  }
  .head {
    display: flex;
    justify-content: space-between;
    align-items: center;
  }
  h2 {
    font-size: 17px;
    margin: 0;
  }
  .row {
    display: flex;
    align-items: center;
    gap: 10px;
    font-size: 14px;
  }
  .name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .state {
    color: var(--muted);
    font-size: 13px;
    text-align: right;
  }
  .x {
    background: none;
    border: 0;
    color: var(--bad);
    font-size: 15px;
    padding: 2px 4px;
  }
  .form {
    display: grid;
    gap: 8px;
  }
  input,
  select {
    font: inherit;
    font-size: 16px;
    color: var(--text);
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    padding: 8px 10px;
  }
  .buttons {
    display: flex;
    gap: 8px;
  }
  .buttons button {
    font: inherit;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 9px 14px;
  }
  .buttons .primary {
    background: var(--accent);
    border-color: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
    font-weight: 600;
  }
  button:disabled {
    opacity: 0.5;
  }
  .link {
    font: inherit;
    font-size: 15px;
    background: none;
    border: 0;
    padding: 2px 0;
    color: var(--accent);
    justify-self: start;
  }
  .muted {
    color: var(--muted);
    font-size: 13px;
    margin: 0;
  }
  .error {
    color: var(--bad);
    margin: 0;
    font-size: 14px;
  }
  .add-first {
    font: inherit;
    font-size: 14px;
    color: var(--muted);
    background: none;
    border: 1px dashed var(--border);
    border-radius: var(--r-md);
    padding: 10px;
    margin-top: 12px;
    width: 100%;
  }
</style>
