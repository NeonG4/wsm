<script lang="ts">
  import type { WorkstationView } from '../lib/protocol';
  import { ApiError, hub } from '../lib/hub.svelte';

  let { ws }: { ws: WorkstationView } = $props();

  let fetched = $state<string | null>(null);
  let outgoing = $state('');
  let busy = $state(false);
  let notice = $state<{ text: string; error: boolean } | null>(null);

  const url = $derived(`/api/workstations/${encodeURIComponent(ws.info.id)}/clipboard`);

  async function fetchClipboard() {
    busy = true;
    notice = null;
    try {
      const { text } = await hub.api<{ text: string | null }>(url);
      fetched = text ?? '';
      if (text == null) notice = { text: 'The clipboard has no text right now.', error: false };
    } catch (e) {
      notice = { text: e instanceof ApiError ? e.message : 'Couldn’t read the clipboard.', error: true };
    } finally {
      busy = false;
    }
  }

  async function copyHere() {
    try {
      await navigator.clipboard.writeText(fetched ?? '');
      notice = { text: 'Copied to this phone.', error: false };
    } catch {
      notice = { text: 'This phone didn’t allow copying; select the text and copy it instead.', error: true };
    }
  }

  async function send(e: SubmitEvent) {
    e.preventDefault();
    busy = true;
    notice = null;
    try {
      await hub.api(url, { method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ text: outgoing }) });
      notice = { text: `Sent to ${ws.info.name}'s clipboard.`, error: false };
      outgoing = '';
    } catch (e) {
      notice = { text: e instanceof ApiError ? e.message : 'Couldn’t set the clipboard.', error: true };
    } finally {
      busy = false;
    }
  }
</script>

<section class="panel">
  <h2>Clipboard</h2>
  {#if notice}<p class="notice" class:error={notice.error}>{notice.text}</p>{/if}

  {#if ws.capabilities.clipboard.read}
    <button disabled={busy} onclick={fetchClipboard}>Get {ws.info.name}'s clipboard</button>
    {#if fetched}
      <pre>{fetched}</pre>
      <button onclick={copyHere}>Copy to this phone</button>
    {/if}
  {/if}

  {#if ws.capabilities.clipboard.write}
    <form onsubmit={send}>
      <textarea bind:value={outgoing} rows="3" placeholder="Text to put on {ws.info.name}'s clipboard"></textarea>
      <button type="submit" disabled={busy || !outgoing}>Send to its clipboard</button>
    </form>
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
  button {
    font: inherit;
    font-size: 15px;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 10px 12px;
  }
  button:disabled {
    opacity: 0.6;
  }
  pre {
    margin: 0;
    max-height: 200px;
    overflow: auto;
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    padding: 8px 10px;
    font-size: 13px;
    white-space: pre-wrap;
    word-break: break-word;
  }
  form {
    display: grid;
    gap: 8px;
  }
  textarea {
    font: inherit;
    font-size: 16px;
    color: var(--text);
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 10px 12px;
    resize: vertical;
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
