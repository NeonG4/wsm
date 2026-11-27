<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import { claude } from '../lib/claude.svelte';
  import { ApiError, hub } from '../lib/hub.svelte';
  import { ago } from '../lib/format';
  import type { ClaudeAnswer, ClaudeAsk } from '../lib/protocol';

  /**
   * Claude Code remote: answer its permission prompts and tell it what to do next while you're
   * away from the desk (away mode), and send messages to sessions for their next stop.
   */
  let { now }: { now: number } = $props();

  let busy = $state<string | null>(null);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  /** Reply / deny-note text per ask, and message text per session. */
  let texts = $state<Record<string, string>>({});
  let denying = $state<string | null>(null);
  let messaging = $state<string | null>(null);

  onMount(() => claude.start(true));
  onDestroy(() => claude.start(false));

  const folder = (cwd: string) => cwd.replace(/[\\/]+$/, '').split(/[\\/]/).pop() || cwd;
  const wsName = (id: string) => claude.overview?.workstations.find((w) => w.id === id)?.name ?? 'a workstation';

  async function act(key: string, run: () => Promise<unknown>, done?: string) {
    if (busy) return;
    busy = key;
    error = null;
    notice = null;
    try {
      await run();
      if (done) notice = done;
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t reach the hub.';
    } finally {
      busy = null;
      await claude.refresh();
    }
  }

  function answer(a: ClaudeAsk, answer: ClaudeAnswer, done: string) {
    act(a.id, () =>
      hub.api(`/api/claude/asks/${encodeURIComponent(a.workstation_id)}/${encodeURIComponent(a.id)}`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(answer),
      }),
      done,
    );
    denying = null;
    delete texts[a.id];
  }

  function setAway(id: string, away: boolean) {
    act(`away:${id}`, () =>
      hub.api(`/api/workstations/${encodeURIComponent(id)}/claude/away`, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ away }),
      }),
    );
  }

  function sendMessage(wsId: string, sessionId: string) {
    const key = `${wsId}:${sessionId}`;
    const text = (texts[key] ?? '').trim();
    if (!text) return;
    act(
      key,
      () =>
        hub.api(`/api/workstations/${encodeURIComponent(wsId)}/claude/message`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ session_id: sessionId, text }),
        }),
      'Sent. Claude gets it the next time that session stops.',
    );
    delete texts[key];
    messaging = null;
  }
</script>

<header>
  <a class="back" href="#/">‹ All</a>
  <h1>Claude Code</h1>
  <p class="sub">
    In <b>away mode</b>, Claude Code's permission prompts and “what next?” come here instead of the terminal. Off, it asks
    in its terminal as usual.
  </p>
</header>

{#if error}<p class="error" role="alert">{error}</p>{/if}
{#if notice}<p class="ok" role="status">{notice}</p>{/if}

{#if claude.overview === null}
  <p class="muted">Loading…</p>
{:else}
  {#each claude.asks as a (a.workstation_id + a.id)}
    <section class="ask" aria-label="Claude Code is waiting">
      <p class="where">{wsName(a.workstation_id)} · {folder(a.cwd)} · {ago(a.created_ms, now)}</p>
      {#if a.kind === 'permission'}
        <p class="what">Wants to use <b>{a.tool ?? 'a tool'}</b></p>
        {#if a.detail}<pre>{a.detail}</pre>{/if}
        {#if denying === a.id}
          <input bind:value={texts[a.id]} placeholder="Why not, or what to do instead (optional)" maxlength="2000" />
          <div class="row">
            <button class="danger" disabled={busy !== null} onclick={() => answer(a, { type: 'deny', message: texts[a.id] ?? '' }, 'Denied.')}>Deny</button>
            <button onclick={() => (denying = null)}>Back</button>
          </div>
        {:else}
          <div class="row">
            <button class="primary" disabled={busy !== null} onclick={() => answer(a, { type: 'allow' }, 'Allowed.')}>
              {busy === a.id ? 'Working…' : 'Allow'}
            </button>
            <button disabled={busy !== null} onclick={() => (denying = a.id)}>Deny…</button>
            <button class="quiet" disabled={busy !== null} onclick={() => answer(a, { type: 'release' }, 'Left for the terminal.')}>Ask in the terminal</button>
          </div>
        {/if}
      {:else}
        <p class="what">Finished. Anything else?</p>
        {#if a.detail}<p class="said">{a.detail}</p>{/if}
        <textarea bind:value={texts[a.id]} rows="3" placeholder="Tell Claude what to do next" maxlength="2000"></textarea>
        <div class="row">
          <button
            class="primary"
            disabled={busy !== null || !(texts[a.id] ?? '').trim()}
            onclick={() => answer(a, { type: 'reply', text: (texts[a.id] ?? '').trim() }, 'Sent. Claude is working on it.')}
          >
            {busy === a.id ? 'Sending…' : 'Send'}
          </button>
          <button class="quiet" disabled={busy !== null} onclick={() => answer(a, { type: 'release' }, 'Okay, it stops there.')}>Let it stop</button>
        </div>
      {/if}
    </section>
  {/each}

  {#if claude.asks.length === 0}
    <p class="muted center">Nothing is waiting for you.</p>
  {/if}

  {#each claude.overview.workstations as w (w.id)}
    <section class="panel">
      <div class="ws-head">
        <h2><span class="dot {w.online ? 'online' : 'shut_down'}"></span>{w.name}</h2>
        {#if w.remote}
          <label class="away">
            <span>Away mode</span>
            <input
              type="checkbox"
              role="switch"
              checked={w.away}
              disabled={!w.online || busy !== null}
              onchange={(e) => setAway(w.id, (e.target as HTMLInputElement).checked)}
            />
          </label>
        {/if}
      </div>
      {#if !w.remote}
        <p class="muted small">
          To answer Claude Code from here, turn on <b>Claude Code remote</b> on {w.name}'s settings page.
        </p>
      {/if}
      {#if w.sessions.length === 0}
        <p class="muted small">No Claude Code sessions in the last day.</p>
      {/if}
      {#each w.sessions as s (s.session_id)}
        {@const key = `${w.id}:${s.session_id}`}
        <div class="session">
          <div class="s-head">
            <span class="folder">{folder(s.cwd)}</span>
            <span class="state" class:working={s.state === 'working'}>{s.state === 'working' ? 'working…' : 'done'} · {ago(s.updated_ms, now)}</span>
          </div>
          {#if s.last_message}<p class="said small">{s.last_message}</p>{/if}
          {#if w.remote}
            {#if messaging === key}
              <textarea bind:value={texts[key]} rows="2" placeholder="For the next time it stops" maxlength="2000"></textarea>
              <div class="row">
                <button class="primary" disabled={busy !== null || !(texts[key] ?? '').trim()} onclick={() => sendMessage(w.id, s.session_id)}>Send</button>
                <button onclick={() => (messaging = null)}>Cancel</button>
              </div>
            {:else}
              <button class="link" onclick={() => (messaging = key)}>Message this session</button>
            {/if}
          {/if}
        </div>
      {/each}
    </section>
  {/each}

  {#if claude.overview.workstations.length === 0}
    <p class="muted center">
      No workstation has Claude Code connected. On a workstation's settings page, turn on <b>Connect Claude Code</b>, then
      <b>Claude Code activity</b> and <b>Claude Code remote</b>.
    </p>
  {/if}
{/if}

<style>
  header {
    margin-bottom: 12px;
  }
  .back {
    color: var(--accent);
    text-decoration: none;
    font-size: 17px;
    display: inline-block;
    padding: 6px 0;
  }
  h1 {
    margin: 4px 0;
    font-size: 22px;
  }
  .sub,
  .muted {
    color: var(--muted);
  }
  .sub {
    margin: 0;
    font-size: 14px;
  }
  .small {
    font-size: 13px;
    margin: 4px 0 0;
  }
  .center {
    text-align: center;
    padding: 16px;
  }
  .error {
    color: var(--bad);
  }
  .ok {
    color: var(--ok);
  }
  .ask {
    background: var(--surface);
    border: 1px solid var(--accent);
    border-radius: var(--r-lg);
    padding: 12px 14px;
    margin-bottom: 12px;
    display: grid;
    gap: 8px;
  }
  .ask p {
    margin: 0;
  }
  .where {
    font-size: 12px;
    color: var(--muted);
  }
  .what {
    font-weight: 600;
  }
  .said {
    color: var(--muted);
    overflow-wrap: anywhere;
  }
  pre {
    margin: 0;
    padding: 8px 10px;
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    font-size: 13px;
    max-height: 200px;
    overflow-y: auto;
  }
  .row {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
  }
  button,
  input:not([type='checkbox']),
  textarea {
    font: inherit;
    font-size: 15px;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 8px 14px;
  }
  input:not([type='checkbox']),
  textarea {
    width: 100%;
    background: var(--bg);
    font-size: 16px;
    resize: vertical;
  }
  button:disabled {
    opacity: 0.5;
  }
  .primary {
    background: var(--accent);
    border-color: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
    font-weight: 600;
  }
  .danger {
    background: var(--bad);
    border-color: var(--bad);
    color: #1a0b0b;
    font-weight: 600;
  }
  .quiet {
    background: none;
  }
  .link {
    justify-self: start;
    background: none;
    border: 0;
    padding: 4px 0;
    color: var(--accent);
    font-size: 14px;
  }
  .panel {
    background: var(--glass);
    border: 1px solid var(--line);
    border-radius: var(--r-lg);
    padding: 12px 14px;
    margin-bottom: 12px;
  }
  .ws-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
  }
  h2 {
    font-size: 17px;
    margin: 0;
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .away {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 14px;
  }
  .away input {
    width: 22px;
    height: 22px;
  }
  .session {
    border-top: 1px solid var(--border);
    margin-top: 10px;
    padding-top: 8px;
    display: grid;
    gap: 6px;
  }
  .s-head {
    display: flex;
    justify-content: space-between;
    gap: 8px;
    font-size: 14px;
  }
  .folder {
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .state {
    color: var(--muted);
    white-space: nowrap;
  }
  .state.working {
    color: var(--accent);
  }
</style>
