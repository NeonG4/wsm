<script lang="ts">
  import { PairError, hub } from '../lib/hub.svelte';

  /** Point this phone at the hub's new address after it moved (`wsm hub import`). */
  let open = $state(false);
  let address = $state('');
  let busy = $state(false);
  let message = $state<{ text: string; error: boolean } | null>(null);

  async function move() {
    busy = true;
    message = null;
    try {
      await hub.moveHub(address);
      message = { text: 'Connected to the hub at its new address.', error: false };
      open = false;
    } catch (e) {
      message = { text: e instanceof PairError ? e.message : 'Couldn’t switch.', error: true };
    } finally {
      busy = false;
    }
  }
</script>

<section class="panel">
  <div class="head">
    <h2>Hub address</h2>
    {#if !open}<button class="link" onclick={() => ((open = true), (address = ''))}>Change…</button>{/if}
  </div>
  <p class="muted">{hub.settings.hubUrl || location.origin}</p>
  {#if open}
    <p class="muted small">
      Moved the hub to another computer with <code>wsm hub export</code> / <code>import</code>? Type its new tailnet
      address. This phone stays paired.
    </p>
    <input bind:value={address} placeholder="https://pi.tail1234.ts.net" autocapitalize="off" autocorrect="off" spellcheck="false" inputmode="url" />
    <div class="row">
      <button class="primary" onclick={move} disabled={busy || !address.trim()}>{busy ? 'Checking…' : 'Switch'}</button>
      <button onclick={() => (open = false)}>Cancel</button>
    </div>
  {/if}
  {#if message}<p class="small" class:error={message.error} class:ok={!message.error}>{message.text}</p>{/if}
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
  .head {
    display: flex;
    justify-content: space-between;
    align-items: center;
  }
  h2 {
    font-size: 17px;
    margin: 0;
  }
  p {
    margin: 0;
  }
  .muted {
    color: var(--muted);
    overflow-wrap: anywhere;
  }
  .small {
    font-size: 13px;
  }
  .error {
    color: var(--bad);
  }
  .ok {
    color: var(--ok);
  }
  input {
    font: inherit;
    font-size: 16px;
    color: var(--text);
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 10px 12px;
  }
  .row {
    display: flex;
    gap: 8px;
  }
  button {
    font: inherit;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 9px 14px;
  }
  .primary {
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
    background: none;
    border: 0;
    padding: 2px 0;
    color: var(--accent);
    font-size: 15px;
  }
</style>
