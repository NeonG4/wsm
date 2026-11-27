<script lang="ts">
  import { onMount, tick } from 'svelte';
  import { ApiError, hub } from '../lib/hub.svelte';
  import type { PendingAction } from '../lib/protocol';
  import Confirmations from './Confirmations.svelte';
  import { localZone } from '../lib/schedules.svelte';

  type Turn = { who: 'you' | 'claude'; text: string; actions?: string[]; error?: boolean };
  type Answer = { reply: string; conversation_id: string; actions: string[]; pending: PendingAction[] };

  // Kept for the session, so leaving and coming back keeps the conversation.
  const KEY = 'wsm.ask.v1';
  function restore(): { turns: Turn[]; conversation: string | null } {
    try {
      return JSON.parse(sessionStorage.getItem(KEY) ?? '') ?? { turns: [], conversation: null };
    } catch {
      return { turns: [], conversation: null };
    }
  }
  const saved = restore();
  let turns = $state<Turn[]>(saved.turns);
  let conversation = $state<string | null>(saved.conversation);
  let text = $state('');
  let busy = $state(false);
  let enabled = $state<boolean | null>(null);
  let field = $state<HTMLTextAreaElement | null>(null);
  type Note = { id: string; text: string; created_ms: number };
  let notes = $state<Note[] | null>(null);
  let showNotes = $state(false);
  let log = $state<HTMLElement | null>(null);
  /** What Claude is doing right now, and its reply as it's written. */
  let live = $state<{ status: string; text: string } | null>(null);
  /** Risky actions waiting for the user's OK (Confirm / Cancel cards). */
  let confirmations = $state<Confirmations | null>(null);

  $effect(() => {
    try {
      sessionStorage.setItem(KEY, JSON.stringify({ turns: turns.slice(-40), conversation }));
    } catch {
      // Private mode: the conversation just isn't kept.
    }
  });

  onMount(() => {
    // `#/ask?q=…` (e.g. "Ask Claude about this" on a chart) starts with that question typed in.
    const q = new URLSearchParams(location.hash.split('?')[1] ?? '').get('q');
    if (q) {
      text = q.slice(0, 2000);
      history.replaceState(null, '', '#/ask');
    }
    (async () => {
      try {
        enabled = (await hub.api<{ enabled: boolean }>('/api/assistant')).enabled;
      } catch {
        enabled = false;
      }
      scrollDown();
    })();
  });

  async function scrollDown() {
    await tick();
    log?.lastElementChild?.scrollIntoView({ block: 'end', behavior: 'smooth' });
  }

  const SUGGESTIONS = [
    'How are my computers doing?',
    'Why is my PC slow?',
    'What’s playing?',
    'Remember that Thunderbolt is my gaming PC',
  ];

  async function ask(question = text) {
    const q = question.trim();
    if (!q || busy) return;
    turns = [...turns, { who: 'you', text: q }];
    text = '';
    busy = true;
    scrollDown();
    live = { status: 'Thinking…', text: '' };
    let answer: Answer | null = null;
    let failed: string | null = null;
    try {
      await hub.stream(
        '/api/assistant?stream=1',
        {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          // No id yet means this chat is new: don't pick up an earlier one.
          body: JSON.stringify({ text: q, conversation_id: conversation, new_conversation: conversation === null, tz: localZone() }),
        },
        (line) => {
          const l = line as { type: string; text?: string; message?: string } & Answer;
          if (!live) return;
          if (l.type === 'status') live.status = l.text ?? '';
          else if (l.type === 'delta') live.text += l.text ?? '';
          else if (l.type === 'reset') live.text = '';
          else if (l.type === 'answer') answer = l;
          else if (l.type === 'error') failed = l.message ?? 'Claude couldn’t answer.';
          scrollDown();
        },
      );
    } catch (e) {
      failed = e instanceof ApiError ? e.message : 'Couldn’t reach the hub.';
    }
    const a = answer as Answer | null;
    if (a) {
      conversation = a.conversation_id;
      turns = [...turns, { who: 'claude', text: a.reply, actions: a.actions }];
    } else {
      turns = [...turns, { who: 'claude', text: failed ?? 'The answer got lost on the way. Try again.', error: true }];
    }
    live = null;
    busy = false;
    await confirmations?.refresh();
    scrollDown();
  }

  async function toggleNotes() {
    showNotes = !showNotes;
    if (!showNotes) return;
    try {
      notes = await hub.api<Note[]>('/api/assistant/memories');
    } catch {
      notes = [];
    }
  }

  async function forgetNote(id: string) {
    try {
      await hub.api(`/api/assistant/memories/${encodeURIComponent(id)}`, { method: 'DELETE' });
      notes = (notes ?? []).filter((n) => n.id !== id);
    } catch (e) {
      alert(e instanceof ApiError ? e.message : 'Couldn’t reach the hub.');
    }
  }

  function newChat() {
    turns = [];
    conversation = null;
    field?.focus();
  }

  function onKey(e: KeyboardEvent) {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      ask();
    }
  }
</script>

<header>
  <a class="back" href="#/">‹ Workstations</a>
  <div class="title-row">
    <h1>Ask Claude</h1>
    <div class="buttons">
      {#if enabled}<button onclick={toggleNotes} aria-expanded={showNotes}>Memory</button>{/if}
      {#if turns.length}<button class="new" onclick={newChat}>New chat</button>{/if}
    </div>
  </div>
</header>

{#if showNotes}
  <section class="panel notes">
    <p><b>What Claude remembers</b></p>
    {#if notes === null}
      <p class="muted">Loading…</p>
    {:else if !notes.length}
      <p class="muted">Nothing yet. Tell Claude “remember that …” and it keeps it for later conversations.</p>
    {:else}
      <ul>
        {#each notes as n (n.id)}
          <li><span>{n.text}</span><button class="forget" onclick={() => forgetNote(n.id)} aria-label="Forget: {n.text}">Forget</button></li>
        {/each}
      </ul>
    {/if}
  </section>
{/if}

{#if enabled === false}
  <section class="panel">
    <p>Claude isn’t set up yet.</p>
    <p class="muted">
      Claude runs as Claude Code on the primary workstation, with your Claude account. Install Claude Code there and sign
      in, then open its settings (tray icon → Open settings), turn Claude on under <b>Assistant</b>, and tick what Claude
      may do in each workstation’s <b>Claude</b> columns.
    </p>
  </section>
{:else}
  <div class="log" bind:this={log} aria-live="polite">
    {#if !turns.length}
      <p class="muted intro">
        Ask about your workstations or tell them what to do. Claude can only use what you allowed in each workstation’s
        Claude columns, can search the web if you let it, and remembers what you ask it to.
      </p>
      <div class="chips">
        {#each SUGGESTIONS as s (s)}<button onclick={() => ask(s)} disabled={!enabled}>{s}</button>{/each}
      </div>
    {/if}
    {#each turns as t, i (i)}
      <div class="bubble {t.who}" class:error={t.error}>
        {t.text}
        {#if t.actions?.length}
          <ul class="actions">{#each t.actions as a (a)}<li>{a}</li>{/each}</ul>
        {/if}
      </div>
    {/each}
    {#if enabled}
      <Confirmations
        bind:this={confirmations}
        onresult={(r) => {
          turns = [...turns, { who: 'claude', text: r.text, actions: r.actions, error: r.error }];
          scrollDown();
        }}
      />
    {/if}
    {#if live}
      <div class="bubble claude live" aria-label="Claude is working">
        <div class="status">
          <span class="dots" aria-hidden="true"><span></span><span></span><span></span></span>{live.status}
        </div>
        {#if live.text}<div class="draft">{live.text}</div>{/if}
      </div>
    {/if}
  </div>

  <form class="compose" onsubmit={(e) => (e.preventDefault(), ask())}>
    <textarea
      bind:this={field}
      bind:value={text}
      rows="1"
      placeholder="Ask, or tap the mic on the keyboard"
      aria-label="Message to Claude"
      onkeydown={onKey}
      disabled={!enabled}
    ></textarea>
    <button class="send" type="submit" disabled={busy || !text.trim() || !enabled} aria-label="Send">↑</button>
  </form>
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
  .title-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }
  h1 {
    margin: 6px 0 0;
    font-size: 22px;
  }
  button {
    font: inherit;
    font-size: 14px;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-radius: 999px;
    padding: 7px 12px;
  }
  .panel {
    background: var(--glass);
    border: 1px solid var(--line);
    border-radius: var(--r-lg);
    padding: 14px 16px;
  }
  .panel p {
    margin: 0 0 8px;
  }
  .buttons {
    display: flex;
    gap: 8px;
  }
  .notes {
    margin-bottom: 12px;
  }
  .notes ul {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .notes li {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 8px 0;
    border-top: 1px solid var(--border);
  }
  .notes li span {
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .forget {
    flex-shrink: 0;
    font-size: 13px;
    padding: 5px 10px;
    color: var(--bad);
  }
  .muted {
    color: var(--muted);
    font-size: 14px;
  }
  .log {
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding-bottom: 96px;
  }
  .intro {
    margin: 8px 0;
  }
  .chips {
    display: flex;
    flex-wrap: wrap;
    gap: 8px;
  }
  .bubble {
    max-width: 85%;
    padding: 10px 14px;
    border-radius: 18px;
    line-height: 1.4;
    white-space: pre-wrap;
    word-break: break-word;
  }
  .bubble.you {
    align-self: flex-end;
    background: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
    border-bottom-right-radius: 6px;
  }
  .bubble.claude {
    align-self: flex-start;
    background: var(--surface);
    border: 1px solid var(--border);
    border-bottom-left-radius: 6px;
  }
  .bubble.error {
    color: var(--bad);
  }
  .actions {
    margin: 8px 0 0;
    padding-left: 18px;
    font-size: 13px;
    color: var(--muted);
  }
  .live .status {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 13px;
    color: var(--muted);
  }
  .live .draft {
    margin-top: 6px;
  }
  .dots {
    display: inline-flex;
    gap: 3px;
    flex-shrink: 0;
  }
  .dots span {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--muted);
    animation: blink 1.2s infinite ease-in-out;
  }
  .dots span:nth-child(2) {
    animation-delay: 0.2s;
  }
  .dots span:nth-child(3) {
    animation-delay: 0.4s;
  }
  @keyframes blink {
    0%,
    80%,
    100% {
      opacity: 0.25;
    }
    40% {
      opacity: 1;
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .dots span {
      animation: none;
      opacity: 0.6;
    }
  }
  .compose {
    position: fixed;
    left: 0;
    right: 0;
    bottom: 0;
    max-width: 640px;
    margin: 0 auto;
    display: flex;
    gap: 8px;
    align-items: flex-end;
    padding: 10px 16px calc(10px + env(safe-area-inset-bottom));
    background: var(--bg);
    border-top: 1px solid var(--border);
  }
  textarea {
    flex: 1;
    font: inherit;
    font-size: 16px;
    color: var(--text);
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 20px;
    padding: 9px 14px;
    resize: none;
    max-height: 120px;
    field-sizing: content;
  }
  .send {
    width: 40px;
    height: 40px;
    padding: 0;
    font-size: 18px;
    font-weight: 700;
    background: var(--accent);
    border-color: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
  }
  .send:disabled {
    opacity: 0.4;
  }
</style>
