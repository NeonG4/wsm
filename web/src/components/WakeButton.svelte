<script lang="ts">
  import type { WorkstationView } from '../lib/protocol';
  import { ApiError, hub } from '../lib/hub.svelte';

  let { ws }: { ws: WorkstationView } = $props();

  let busy = $state(false);
  let notice = $state<{ text: string; error: boolean } | null>(null);

  async function wake() {
    busy = true;
    notice = null;
    try {
      await hub.api(`/api/workstations/${encodeURIComponent(ws.info.id)}/wake`, { method: 'POST' });
      notice = { text: `Wake signal sent. ${ws.info.name} should come online in a minute if Wake-on-LAN is enabled on it.`, error: false };
    } catch (e) {
      notice = { text: e instanceof ApiError ? e.message : 'Couldn’t send the wake signal.', error: true };
    } finally {
      busy = false;
    }
  }
</script>

<div class="wake">
  <button disabled={busy} onclick={wake}>{busy ? 'Sending…' : 'Wake it up'}</button>
  {#if notice}<p class:error={notice.error}>{notice.text}</p>{/if}
</div>

<style>
  .wake {
    margin: 10px 0;
    display: grid;
    gap: 6px;
  }
  button {
    justify-self: start;
    font: inherit;
    font-weight: 600;
    color: #0b1220;
    background: var(--accent);
    border: 0;
    border-radius: var(--r-md);
    padding: 10px 16px;
  }
  button:disabled {
    opacity: 0.6;
  }
  p {
    margin: 0;
    font-size: 14px;
    color: var(--muted);
  }
  p.error {
    color: var(--bad);
  }
</style>
