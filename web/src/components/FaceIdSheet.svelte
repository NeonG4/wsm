<script lang="ts">
  import { faceIdPrompt } from '../lib/faceid.svelte';
</script>

{#if faceIdPrompt.open}
  <div class="backdrop" role="presentation" onclick={() => faceIdPrompt.cancel()}></div>
  <div class="sheet" role="dialog" aria-modal="true" aria-label="Confirm with Face ID">
    <h3>Confirm it's you</h3>
    <p>This action needs Face ID. One check covers the next 5 minutes.</p>
    {#if faceIdPrompt.error}<p class="error">{faceIdPrompt.error}</p>{/if}
    <div class="actions">
      <button onclick={() => faceIdPrompt.cancel()}>Cancel</button>
      <button class="primary" disabled={faceIdPrompt.busy} onclick={() => faceIdPrompt.confirm()}>
        {faceIdPrompt.busy ? 'Checking…' : 'Use Face ID'}
      </button>
    </div>
  </div>
{/if}

<style>
  .backdrop {
    position: fixed;
    inset: 0;
    background: rgba(0, 0, 0, 0.5);
    z-index: 40;
  }
  .sheet {
    position: fixed;
    left: 0;
    right: 0;
    bottom: 0;
    z-index: 41;
    max-width: 640px;
    margin: 0 auto;
    background: var(--surface);
    border-top: 1px solid var(--border);
    border-radius: var(--r-lg) var(--r-lg) 0 0;
    padding: 18px 16px calc(18px + env(safe-area-inset-bottom));
  }
  h3 {
    margin: 0 0 6px;
    font-size: 18px;
  }
  p {
    margin: 0 0 12px;
    color: var(--muted);
    font-size: 14px;
  }
  .error {
    color: var(--bad);
  }
  .actions {
    display: flex;
    gap: 8px;
  }
  button {
    flex: 1;
    font: inherit;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 12px;
  }
  .primary {
    background: var(--accent);
    border-color: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
    font-weight: 600;
  }
  button:disabled {
    opacity: 0.6;
  }
</style>
