<script lang="ts">
  import type { Location, WorkstationView } from '../lib/protocol';
  import { ApiError, hub } from '../lib/hub.svelte';

  let { ws }: { ws: WorkstationView } = $props();

  let location = $state<Location | null>(null);
  let busy = $state(false);
  let error = $state<string | null>(null);

  async function locate() {
    busy = true;
    error = null;
    try {
      location = await hub.api<Location>(`/api/workstations/${encodeURIComponent(ws.info.id)}/location`);
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t get the location.';
    } finally {
      busy = false;
    }
  }

  function accuracy(m: number | null) {
    if (m == null) return '';
    return m >= 1000 ? `within about ${Math.round(m / 1000)} km` : `within about ${Math.round(m)} m`;
  }

  const mapsUrl = $derived(
    location
      ? `https://maps.apple.com/?ll=${location.latitude},${location.longitude}&q=${encodeURIComponent(ws.info.name)}`
      : null,
  );
</script>

<section class="panel">
  <div class="row">
    <strong>Location</strong>
    <button disabled={busy} onclick={locate}>{busy ? 'Locating…' : location ? 'Update' : 'Locate'}</button>
  </div>
  {#if error}
    <p class="error">{error}</p>
  {:else if location}
    <p>
      {location.place ?? `${location.latitude.toFixed(5)}, ${location.longitude.toFixed(5)}`}
      <span class="muted">· {accuracy(location.accuracy_m)}{location.source === 'ip' ? ' (approximate, from its internet address)' : ''}</span>
    </p>
    {#if mapsUrl}<a class="maps" href={mapsUrl} target="_blank" rel="noreferrer">Open in Maps</a>{/if}
  {:else}
    <p class="muted">Find out where {ws.info.name} is right now.</p>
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
    gap: 8px;
  }
  .row {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }
  p {
    margin: 0;
    font-size: 15px;
  }
  .muted {
    color: var(--muted);
    font-size: 13px;
  }
  .error {
    color: var(--bad);
    font-size: 14px;
  }
  button {
    font: inherit;
    font-size: 14px;
    color: var(--accent);
    background: none;
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    padding: 6px 12px;
  }
  button:disabled {
    opacity: 0.6;
  }
  .maps {
    color: var(--accent);
    font-size: 14px;
    justify-self: start;
  }
</style>
