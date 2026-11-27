<script lang="ts">
  import { onMount } from 'svelte';
  import { ApiError, hub } from '../lib/hub.svelte';
  import { duration } from '../lib/format';
  import type { AgentRun } from '../lib/protocol';

  /** One background agent: its task, each step as it works, then its report. */
  let { id, now }: { id: string; now: number } = $props();

  let run = $state<AgentRun | null>(null);
  let missing = $state(false);
  let error = $state<string | null>(null);
  let confirmStop = $state(false);
  let busy = $state(false);

  async function load() {
    try {
      run = await hub.api<AgentRun>(`/api/agents/${encodeURIComponent(id)}`);
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) missing = true;
    }
  }

  onMount(() => {
    load();
    const timer = setInterval(() => document.visibilityState === 'visible' && run?.status === 'running' && load(), 2000);
    return () => clearInterval(timer);
  });

  async function stopOrRemove() {
    if (!run || busy) return;
    busy = true;
    try {
      await hub.api(`/api/agents/${encodeURIComponent(run.id)}`, { method: 'DELETE' });
      if (run.status === 'running') {
        await load();
      } else {
        location.hash = '#/';
      }
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t do that.';
    } finally {
      busy = false;
      confirmStop = false;
    }
  }

  const label: Record<AgentRun['status'], string> = { running: 'Working', done: 'Done', failed: 'Didn’t finish', cancelled: 'Stopped' };
  const time = (ms: number) => new Date(ms).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
</script>

<header>
  <a class="back" href="#/">‹ Workstations</a>
  <h1>{run?.title ?? 'Agent'}</h1>
  {#if run}
    <p class="meta">
      <span class="badge {run.status}">{label[run.status]}</span>
      {run.status === 'running' ? `for ${duration((now - run.started_ms) / 1000)}` : `took ${duration(((run.finished_ms ?? now) - run.started_ms) / 1000)}`}
      · started {time(run.started_ms)} from {run.created_by_name}
    </p>
  {/if}
</header>

{#if missing}
  <p class="muted">This agent isn’t around any more.</p>
{:else if run}
  {#if run.result}
    <section class="panel report" class:bad={run.status === 'failed'}>
      <h2>{run.status === 'done' ? 'Report' : 'What happened'}</h2>
      <p class="body">{run.result}</p>
      {#if run.actions.length}
        <ul class="actions">{#each run.actions as a (a)}<li>{a}</li>{/each}</ul>
      {/if}
    </section>
  {:else if run.draft}
    <section class="panel">
      <h2>Writing</h2>
      <p class="body draft">{run.draft}</p>
    </section>
  {/if}

  {#if run.messages?.length}
    <section class="panel letters">
      <h2>To you</h2>
      {#each run.messages as m, i (i)}
        <article>
          <h3>{m.title}<span class="when">{time(m.at_ms)}</span></h3>
          {#if m.body}<p class="body">{m.body}</p>{/if}
        </article>
      {/each}
    </section>
  {/if}

  <section class="panel">
    <h2>Steps</h2>
    <ol class="steps">
      {#each run.steps as s, i (i)}
        <li class:current={run.status === 'running' && i === run.steps.length - 1}>
          <span class="when">{time(s.at_ms)}</span><span>{s.text}</span>
        </li>
      {/each}
    </ol>
  </section>

  <section class="panel">
    <h2>Task</h2>
    <p class="body muted">{run.task}</p>
  </section>

  {#if error}<p class="error">{error}</p>{/if}
  <div class="buttons">
    {#if confirmStop}
      <button class="danger" onclick={stopOrRemove} disabled={busy}>{run.status === 'running' ? 'Stop it' : 'Remove it'}</button>
      <button onclick={() => (confirmStop = false)}>Keep</button>
    {:else}
      <button onclick={() => (confirmStop = true)}>{run.status === 'running' ? 'Stop agent' : 'Remove'}</button>
    {/if}
  </div>
{:else}
  <p class="muted">Loading…</p>
{/if}

<style>
  header {
    margin-bottom: 12px;
  }
  .back {
    color: var(--accent);
    text-decoration: none;
    font-size: 15px;
  }
  h1 {
    margin: 6px 0 4px;
    font-size: 22px;
    overflow-wrap: anywhere;
  }
  .meta {
    margin: 0;
    color: var(--muted);
    font-size: 14px;
  }
  .badge {
    display: inline-block;
    font-size: 12px;
    font-weight: 600;
    padding: 2px 8px;
    border-radius: 999px;
    margin-right: 4px;
    background: var(--surface-active);
    color: var(--ok);
  }
  .badge.running {
    color: var(--accent);
  }
  .badge.failed {
    color: var(--bad);
  }
  .badge.cancelled {
    color: var(--muted);
  }
  .panel {
    background: var(--glass);
    border: 1px solid var(--line);
    border-radius: var(--r-lg);
    padding: 12px 16px;
    margin-bottom: 12px;
  }
  .report.bad {
    border-color: var(--bad);
  }
  .letters {
    border-color: var(--accent-2);
    display: grid;
    gap: 12px;
  }
  .letters h2 {
    margin: 0;
    color: var(--accent-2);
  }
  .letters h3 {
    margin: 0 0 4px;
    font-size: 16px;
    display: flex;
    justify-content: space-between;
    gap: 10px;
    overflow-wrap: anywhere;
  }
  .letters h3 .when {
    font-size: 13px;
  }
  h2 {
    font-size: 13px;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--muted);
    margin: 0 0 8px;
    font-weight: 600;
  }
  .body {
    margin: 0;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    line-height: 1.45;
  }
  .draft {
    color: var(--muted);
  }
  .muted {
    color: var(--muted);
    font-size: 14px;
  }
  .actions {
    margin: 10px 0 0;
    padding-left: 18px;
    font-size: 13px;
    color: var(--muted);
  }
  .steps {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 6px;
    font-size: 14px;
  }
  .steps li {
    display: grid;
    grid-template-columns: auto 1fr;
    gap: 10px;
  }
  .steps li.current {
    color: var(--accent);
    font-weight: 600;
  }
  .when {
    color: var(--muted);
    font-variant-numeric: tabular-nums;
    font-weight: 400;
  }
  .buttons {
    display: flex;
    gap: 8px;
  }
  button {
    font: inherit;
    font-size: 15px;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 9px 14px;
  }
  .danger {
    color: var(--bad);
  }
  .error {
    color: var(--bad);
    font-size: 14px;
  }
</style>
