<script lang="ts">
  import { onMount } from 'svelte';
  import { ApiError, hub } from '../lib/hub.svelte';
  import { faceIdStatus, faceIdSupported, registerFaceId, type FaceIdStatus } from '../lib/faceid.svelte';

  let status = $state<FaceIdStatus | null>(null);
  let busy = $state(false);
  let error = $state<string | null>(null);

  async function refresh() {
    try {
      status = await faceIdStatus();
    } catch {
      status = null;
    }
  }
  onMount(refresh);

  async function turnOn() {
    busy = true;
    error = null;
    try {
      await registerFaceId();
      await refresh();
    } catch (e) {
      error = e instanceof ApiError || e instanceof Error ? e.message : 'Couldn’t set up Face ID.';
    } finally {
      busy = false;
    }
  }

  async function turnOff() {
    busy = true;
    error = null;
    try {
      await hub.api('/api/faceid', { method: 'DELETE' });
      await refresh();
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t turn off Face ID.';
    } finally {
      busy = false;
    }
  }
</script>

{#if faceIdSupported() && status}
  <section class="panel">
    <div class="head">
      <strong>Face ID for risky actions</strong>
      {#if status.registered}<span class="badge">On</span>{/if}
    </div>
    <p class="muted">
      Ask for Face ID before opening a terminal, power actions, ending processes, services, commands, files, the
      clipboard, location and the screen or camera view. One check covers 5 minutes. The hub checks it, so a copied
      pairing token isn't enough on its own.
    </p>
    {#if status.registered}
      <button disabled={busy} onclick={turnOff}>Turn off</button>
    {:else}
      <button class="primary" disabled={busy} onclick={turnOn}>{busy ? 'Setting up…' : 'Turn on Face ID'}</button>
    {/if}
    {#if error}<p class="error">{error}</p>{/if}
  </section>
{/if}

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
    gap: 8px;
    align-items: center;
  }
  .badge {
    font-size: 12px;
    border-radius: 999px;
    padding: 2px 8px;
    background: color-mix(in srgb, var(--ok) 20%, transparent);
    color: var(--ok);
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
  button {
    font: inherit;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 10px 14px;
    justify-self: start;
  }
  .primary {
    background: var(--accent);
    border-color: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
    font-weight: 600;
  }
</style>
