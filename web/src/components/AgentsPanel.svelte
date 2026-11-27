<script lang="ts">
  import { onMount } from 'svelte';
  import { ApiError, hub } from '../lib/hub.svelte';
  import { duration } from '../lib/format';
  import { localZone } from '../lib/schedules.svelte';
  import type { AgentRun } from '../lib/protocol';

  /** Claude's background agents on the home screen: what's working now, and recent reports. */
  let { now }: { now: number } = $props();

  let agents = $state<AgentRun[]>([]);
  let loaded = $state(false);
  let task = $state('');
  let starting = $state(false);
  let error = $state<string | null>(null);
  let composing = $state(false);

  const running = $derived(agents.filter((a) => a.status === 'running'));
  // Finished in the last day, newest first (the full list is on each agent's page).
  const recent = $derived(
    agents.filter((a) => a.status !== 'running' && a.finished_ms && now - a.finished_ms < 86_400_000).slice(0, 3),
  );

  async function load() {
    try {
      agents = await hub.api<AgentRun[]>('/api/agents');
    } catch {
      // Keep what's shown.
    } finally {
      loaded = true;
    }
  }

  onMount(() => {
    load();
    // Quick while something's working, slow otherwise.
    let timer: ReturnType<typeof setTimeout>;
    const tick = () => {
      timer = setTimeout(
        async () => {
          if (document.visibilityState === 'visible') await load();
          tick();
        },
        running.length ? 3000 : 15000,
      );
    };
    tick();
    return () => clearTimeout(timer);
  });

  async function start() {
    const t = task.trim();
    if (!t || starting) return;
    starting = true;
    error = null;
    try {
      const run = await hub.api<AgentRun>('/api/agents', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ task: t, tz: localZone() }),
      });
      agents = [run, ...agents];
      task = '';
      composing = false;
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t start it.';
    } finally {
      starting = false;
    }
  }

  const lastStep = (a: AgentRun) => a.steps[a.steps.length - 1]?.text ?? 'Starting';
  const firstLine = (t: string | null) => (t ?? '').split(/(?<=[.!?])\s/)[0];
</script>

{#if loaded && (agents.length || composing)}
  <section class="panel" aria-label="Agents">
    <div class="head">
      <h2>Agents</h2>
      {#if !composing}<button class="small" onclick={() => (composing = true)}>New</button>{/if}
    </div>
    {#each running as a (a.id)}
      <a class="agent" href="#/agent/{a.id}">
        <span class="dot working" aria-hidden="true"></span>
        <span class="text">
          <strong>{a.title}</strong>
          <span class="muted">{lastStep(a)} · {duration((now - a.started_ms) / 1000)}</span>
        </span>
      </a>
    {/each}
    {#each recent as a (a.id)}
      <a class="agent" href="#/agent/{a.id}">
        <span class="dot {a.status}" aria-hidden="true"></span>
        <span class="text">
          <strong>{a.title}</strong>
          <span class="muted one">{firstLine(a.result)}</span>
        </span>
      </a>
    {/each}
    {#if composing}
      <form class="compose" onsubmit={(e) => (e.preventDefault(), start())}>
        <textarea
          bind:value={task}
          rows="3"
          placeholder="What should it work on? e.g. “When is Thunderbolt busiest this week?”"
          aria-label="Task for a new agent"
        ></textarea>
        {#if error}<p class="error">{error}</p>{/if}
        <div class="row">
          <button type="button" onclick={() => (composing = false)}>Cancel</button>
          <button class="primary" type="submit" disabled={starting || !task.trim()}>{starting ? 'Starting…' : 'Start agent'}</button>
        </div>
      </form>
    {/if}
  </section>
{:else if loaded}
  <button class="start-link" onclick={() => (composing = true)}>+ Start a Claude agent</button>
{/if}

<style>
  .panel {
    background: var(--glass);
    border: 1px solid var(--line);
    border-radius: var(--r-lg);
    padding: 12px 16px;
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
    font-size: 13px;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--muted);
    margin: 0;
    font-weight: 600;
  }
  .agent {
    display: grid;
    grid-template-columns: auto 1fr;
    gap: 10px;
    align-items: center;
    padding-top: 8px;
    border-top: 1px solid var(--border);
    color: var(--text);
    text-decoration: none;
  }
  .text {
    display: grid;
    gap: 2px;
    min-width: 0;
  }
  .muted {
    color: var(--muted);
    font-size: 13px;
  }
  .one {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .dot {
    width: 9px;
    height: 9px;
    border-radius: 50%;
    background: var(--ok);
  }
  .dot.working {
    background: var(--accent);
    animation: pulse 1.4s infinite ease-in-out;
  }
  .dot.failed {
    background: var(--bad);
  }
  .dot.cancelled {
    background: var(--muted);
  }
  @keyframes pulse {
    50% {
      opacity: 0.3;
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .dot.working {
      animation: none;
    }
  }
  button,
  textarea {
    font: inherit;
    font-size: 15px;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 8px 12px;
  }
  textarea {
    width: 100%;
    box-sizing: border-box;
    background: var(--bg);
    font-size: 16px;
    resize: vertical;
  }
  .small {
    padding: 5px 12px;
    font-size: 14px;
  }
  .compose {
    display: grid;
    gap: 8px;
    padding-top: 8px;
    border-top: 1px solid var(--border);
  }
  .row {
    display: flex;
    gap: 8px;
    justify-content: flex-end;
  }
  .primary {
    background: var(--accent);
    border-color: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
    font-weight: 600;
  }
  .primary:disabled {
    opacity: 0.5;
  }
  .error {
    color: var(--bad);
    font-size: 14px;
    margin: 0;
  }
  .start-link {
    background: none;
    border: 0;
    color: var(--accent);
    padding: 0 0 12px;
    font-size: 15px;
  }
</style>
