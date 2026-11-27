<script lang="ts">
  import { onMount } from 'svelte';
  import { ApiError, hub } from '../lib/hub.svelte';
  import type { PendingAction } from '../lib/protocol';

  type Result = { text: string; actions?: string[]; error?: boolean };

  /**
   * Claude's risky actions waiting for the user's OK, with Confirm and Cancel. On the Ask page
   * the outcome goes into the conversation (`onresult`); on the home screen it shows here.
   */
  let { onresult }: { onresult?: (r: Result) => void } = $props();

  let pending = $state<PendingAction[]>([]);
  let deciding = $state<string | null>(null);
  let last = $state<Result | null>(null);
  let lastTimer: ReturnType<typeof setTimeout> | undefined;

  export async function refresh() {
    try {
      pending = await hub.api<PendingAction[]>('/api/assistant/pending');
    } catch {
      // Keep what's shown.
    }
  }

  onMount(() => {
    refresh();
    // Siri or an agent can ask for an OK at any time; also refresh on coming back to the app.
    const timer = setInterval(() => document.visibilityState === 'visible' && refresh(), 5000);
    const onVisible = () => document.visibilityState === 'visible' && refresh();
    document.addEventListener('visibilitychange', onVisible);
    return () => {
      clearInterval(timer);
      document.removeEventListener('visibilitychange', onVisible);
      clearTimeout(lastTimer);
    };
  });

  function tell(r: Result) {
    if (onresult) return onresult(r);
    last = r;
    clearTimeout(lastTimer);
    lastTimer = setTimeout(() => (last = null), 8000);
  }

  async function decide(p: PendingAction, yes: boolean) {
    if (deciding) return;
    deciding = p.id;
    try {
      const path = `/api/assistant/pending/${encodeURIComponent(p.id)}`;
      if (yes) {
        // Face ID first, when it's set up (the hub answers 428 and this retries after it).
        const a = await hub.api<{ reply: string; actions: string[] }>(path, { method: 'POST' });
        tell({ text: a.reply, actions: a.actions });
      } else {
        await hub.api(path, { method: 'DELETE' });
        tell({ text: `Okay, I won’t ${p.description.charAt(0).toLowerCase()}${p.description.slice(1)}.` });
      }
    } catch (e) {
      tell({ text: e instanceof ApiError ? e.message : 'Couldn’t reach the hub.', error: true });
    } finally {
      deciding = null;
      await refresh();
    }
  }
</script>

{#each pending as p (p.id)}
  <div class="confirm" role="group" aria-label="Waiting for your OK">
    <p class="label">Claude is waiting for your OK</p>
    <p class="what">{p.description}</p>
    <div class="choices">
      <button class="yes" onclick={() => decide(p, true)} disabled={deciding !== null}>
        {deciding === p.id ? 'Working…' : 'Confirm'}
      </button>
      <button onclick={() => decide(p, false)} disabled={deciding !== null}>Cancel</button>
    </div>
  </div>
{/each}
{#if last}
  <p class="last" class:error={last.error} role="status">{last.text}</p>
{/if}

<style>
  .confirm {
    align-self: stretch;
    background: var(--surface);
    border: 1px solid var(--accent);
    border-radius: var(--r-lg);
    padding: 12px 14px;
    margin-bottom: 12px;
  }
  .confirm p {
    margin: 0;
  }
  .label {
    font-size: 12px;
    text-transform: uppercase;
    letter-spacing: 0.05em;
    color: var(--muted);
  }
  .what {
    margin: 4px 0 10px !important;
    font-weight: 600;
  }
  .choices {
    display: flex;
    gap: 8px;
  }
  button {
    font: inherit;
    font-size: 15px;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-radius: 999px;
    padding: 8px 16px;
  }
  .yes {
    background: var(--accent);
    border-color: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
    font-weight: 600;
  }
  button:disabled {
    opacity: 0.5;
  }
  .last {
    margin: 0 0 12px;
    font-size: 14px;
    color: var(--ok);
  }
  .last.error {
    color: var(--bad);
  }
</style>
