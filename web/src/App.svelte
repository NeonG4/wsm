<script lang="ts">
  import { hub } from './lib/hub.svelte';
  import { mesh } from './lib/mesh.svelte';
  import { push } from './lib/push.svelte';
  import './lib/faceid.svelte';
  import AgentDetail from './components/AgentDetail.svelte';
  import AgentsPanel from './components/AgentsPanel.svelte';
  import Ask from './components/Ask.svelte';
  import Checks from './components/Checks.svelte';
  import ClaudeRemote from './components/ClaudeRemote.svelte';
  import GroupBar from './components/GroupBar.svelte';
  import { claude } from './lib/claude.svelte';
  import { groups } from './lib/groups.svelte';
  import Confirmations from './components/Confirmations.svelte';
  import FaceIdSheet from './components/FaceIdSheet.svelte';
  import Pair from './components/Pair.svelte';
  import Settings from './components/Settings.svelte';
  import VoiceChat from './components/VoiceChat.svelte';
  import WorkstationCard from './components/WorkstationCard.svelte';
  import WorkstationDetail from './components/WorkstationDetail.svelte';

  const APP_VERSION = __APP_VERSION__;
  // The hub's version, shown next to the app's so a stale deploy is easy to spot.
  let hubVersion = $state<string | null>(null);
  hub
    .api<{ version: string }>('/api/health')
    .then((h) => (hubVersion = h.version))
    .catch(() => {});

  hub.start();
  push.refresh();
  claude.start();

  // Hash routing works in an iOS Home Screen app, which has no back button:
  //   #/   #/w/<id>   #/agent/<id>   #/ask   #/settings   #/voice   #/pair?hub=<url>&code=<code>
  type Route =
    | { page: 'list' }
    | { page: 'detail'; id: string }
    | { page: 'settings' }
    | { page: 'ask' }
    | { page: 'claude' }
    | { page: 'voice' }
    | { page: 'agent'; id: string }
    | { page: 'pair'; hub: string; code: string };

  function parse(hash: string): Route {
    const [path, query = ''] = hash.replace(/^#/, '').split('?');
    const detail = path.match(/^\/w\/(.+)$/);
    if (detail) return { page: 'detail', id: decodeURIComponent(detail[1]) };
    if (path === '/settings') return { page: 'settings' };
    if (path === '/ask') return { page: 'ask' };
    if (path === '/claude') return { page: 'claude' };
    if (path === '/voice') return { page: 'voice' };
    const agent = path.match(/^\/agent\/(.+)$/);
    if (agent) return { page: 'agent', id: decodeURIComponent(agent[1]) };
    if (path === '/pair') {
      const q = new URLSearchParams(query);
      return { page: 'pair', hub: q.get('hub') ?? '', code: q.get('code') ?? '' };
    }
    return { page: 'list' };
  }

  let route = $state(parse(location.hash));
  $effect(() => {
    const onHash = () => {
      route = parse(location.hash);
      window.scrollTo(0, 0);
    };
    window.addEventListener('hashchange', onHash);
    return () => window.removeEventListener('hashchange', onHash);
  });

  // An unpaired phone always lands on the pairing screen; a pairing link always wins.
  const page = $derived(route.page === 'pair' || !hub.paired ? 'pair' : route.page);
  const selected = $derived(route.page === 'detail' ? hub.get(route.id) : undefined);
  // During the brief grace window after opening, keep showing the last known state.
  const hubOnline = $derived(hub.looksOnline);
  // Show "Ask Claude" (and agents) once Claude is turned on at the hub.
  let assistantOn = $state(false);
  $effect(() => {
    if (hub.status !== 'online' || !hub.paired) return;
    hub
      .api<{ enabled: boolean }>('/api/assistant')
      .then((a) => (assistantOn = a.enabled))
      .catch(() => (assistantOn = false));
  });
  const onlineCount = $derived(hub.workstations.filter((w) => w.presence === 'online').length);
  // The home screen's group filter.
  const listed = $derived(
    groups.current ? hub.workstations.filter((w) => groups.current!.workstation_ids.includes(w.info.id)) : hub.workstations,
  );
  // Fresh Claude Code state as soon as the hub is reachable.
  $effect(() => {
    if (hub.status === 'online') claude.refresh();
  });
</script>

{#if hub.paired && page !== 'pair' && hub.problem}
  <div class="banner" class:connecting={hub.status === 'connecting' || hub.viaMesh} role="status">
    {#if hub.viaMesh}
      <span>
        Hub unreachable · connected directly to {mesh.direct.length === 1 ? '1 workstation' : `${mesh.direct.length} workstations`}.
        Schedules, Claude and terminals need the hub.
      </span>
      <button onclick={() => hub.reconnectNow()}>Retry</button>
    {:else if hub.status === 'connecting'}
      Connecting to hub…
    {:else}
      <span>
        {#if hub.diagnosis.kind === 'phone-cant-reach'}
          The hub is running, but this phone can't reach it. <b>Is Tailscale on?</b>
        {:else if hub.diagnosis.kind === 'hub-down'}
          The primary workstation (the hub) is offline{hub.diagnosis.lastSeenMs
            ? `; last check-in ${new Date(hub.diagnosis.lastSeenMs).toLocaleString([], { weekday: 'short', hour: 'numeric', minute: '2-digit' })}`
            : ''}. It may be off or asleep.
        {:else}
          Hub unreachable. Is Tailscale on, and is <code>wsm</code> running on the primary?
        {/if}
      </span>
      <button onclick={() => hub.reconnectNow()}>Retry</button>
    {/if}
  </div>
{/if}

<FaceIdSheet />

<main>
  {#if page === 'pair'}
    {#key route}
      <Pair
        initialHub={route.page === 'pair' ? route.hub : ''}
        initialCode={route.page === 'pair' ? route.code : ''}
      />
    {/key}
  {:else if page === 'settings'}
    <Settings />
  {:else if page === 'ask'}
    <Ask />
  {:else if page === 'claude'}
    <ClaudeRemote now={hub.now} />
  {:else if page === 'voice'}
    <VoiceChat />
  {:else if page === 'agent' && route.page === 'agent'}
    {#key route.id}<AgentDetail id={route.id} now={hub.now} />{/key}
  {:else if page === 'detail' && selected}
    {#key selected.info.id}
      <WorkstationDetail
        ws={selected}
        history={hub.cpuHistory[selected.info.id] ?? []}
        now={hub.now}
        {hubOnline}
        {assistantOn}
      />
    {/key}
  {:else}
    <header>
      <div class="title-row">
        <h1>Workstations</h1>
        <a class="gear" href="#/settings" aria-label="Settings">
          <svg viewBox="0 0 24 24" width="24" height="24" aria-hidden="true">
            <path
              fill="currentColor"
              d="M19.14 12.94a7.07 7.07 0 0 0 0-1.88l2.03-1.58a.5.5 0 0 0 .12-.64l-1.92-3.32a.5.5 0 0 0-.6-.22l-2.39.96a7 7 0 0 0-1.63-.94l-.36-2.54A.5.5 0 0 0 13.9 2h-3.8a.5.5 0 0 0-.5.42l-.36 2.54a7 7 0 0 0-1.63.94l-2.39-.96a.5.5 0 0 0-.6.22L2.7 8.48a.5.5 0 0 0 .12.64l2.03 1.58a7.07 7.07 0 0 0 0 1.88L2.82 14.52a.5.5 0 0 0-.12.64l1.92 3.32a.5.5 0 0 0 .6.22l2.39-.96c.5.38 1.05.7 1.63.94l.36 2.54a.5.5 0 0 0 .5.42h3.8a.5.5 0 0 0 .5-.42l.36-2.54a7 7 0 0 0 1.63-.94l2.39.96a.5.5 0 0 0 .6-.22l1.92-3.32a.5.5 0 0 0-.12-.64zM12 15.5A3.5 3.5 0 1 1 12 8.5a3.5 3.5 0 0 1 0 7z"
            />
          </svg>
        </a>
      </div>
      {#if hub.workstations.length && hubOnline}
        <p class="summary">{onlineCount} of {hub.workstations.length} online</p>
      {/if}
      {#if claude.available || assistantOn}
        <div class="shortcuts">
          {#if assistantOn}<a class="ask" href="#/ask">Ask Claude</a>{/if}
          {#if assistantOn}<a class="ask" href="#/voice">Voice Chat</a>{/if}
          {#if claude.available}<a class="ask" href="#/claude">Claude Code</a>{/if}
        </div>
      {/if}
    </header>

    {#if claude.asks.length && hubOnline}
      <a class="waiting" href="#/claude">
        <b>Claude Code is waiting on you</b>
        <span>
          {claude.asks.length === 1
            ? claude.asks[0].kind === 'permission'
              ? `Wants to use ${claude.asks[0].tool ?? 'a tool'}`
              : 'Finished; anything else?'
            : `${claude.asks.length} prompts`} ›
        </span>
      </a>
    {/if}

    {#if assistantOn && hubOnline}
      <!-- Claude's risky actions waiting for an OK (from Siri, the app or an agent), and its agents. -->
      <Confirmations />
      <AgentsPanel now={hub.now} />
    {/if}

    {#if hub.workstations.length}
      <GroupBar />
      <div class="list">
        {#each listed as ws (ws.info.id)}
          <WorkstationCard {ws} now={hub.now} {hubOnline} />
        {/each}
      </div>
      {#if listed.length === 0}<p class="empty">No workstations in this group yet (Settings → Groups).</p>{/if}
      {#if hubOnline}<Checks now={hub.now} />{/if}
    {:else if hub.status === 'online'}
      <p class="empty">No workstations have connected yet.</p>
    {:else if hub.settling}
      <p class="empty">Connecting…</p>
    {/if}

    <footer>App v{APP_VERSION}{#if hubVersion} · Hub v{hubVersion}{/if}</footer>
  {/if}
</main>

<style>
  main {
    max-width: 640px;
    margin: 0 auto;
    padding: 12px 16px 32px;
  }
  header {
    margin: 8px 0 16px;
  }
  .title-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
  }
  h1 {
    font-size: 22px;
    margin: 0;
  }
  .waiting {
    display: grid;
    gap: 2px;
    text-decoration: none;
    color: var(--text);
    background: var(--surface);
    border: 1px solid var(--accent);
    border-radius: var(--r-lg);
    padding: 12px 14px;
    margin-bottom: 12px;
  }
  .waiting span {
    color: var(--muted);
    font-size: 14px;
  }
  .shortcuts {
    display: flex;
    gap: 8px;
    margin-top: 10px;
  }
  .ask {
    white-space: nowrap;
    color: var(--accent);
    text-decoration: none;
    font-family: var(--font-mono);
    font-size: 11px;
    font-weight: 600;
    text-transform: uppercase;
    letter-spacing: 0.1em;
    padding: 8px 12px;
    border-radius: var(--r-sm);
    border: 1px solid var(--line);
    background: var(--accent-soft);
    box-shadow: 0 0 16px -8px var(--accent);
  }
  .ask:active {
    background: color-mix(in srgb, var(--accent) 25%, transparent);
  }
  .gear {
    margin-left: auto;
    color: var(--muted);
    padding: 8px;
    margin-right: -8px;
    display: flex;
  }
  .summary {
    margin: 6px 0 0;
    color: var(--muted);
    font-family: var(--font-mono);
    font-size: 11px;
    text-transform: uppercase;
    letter-spacing: 0.14em;
  }
  .list {
    display: grid;
    gap: 12px;
  }
  .empty {
    color: var(--muted);
    text-align: center;
    padding: 48px 16px;
  }
  .banner {
    position: sticky;
    top: 0;
    z-index: 10;
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 10px 16px;
    background: color-mix(in srgb, var(--bad) 18%, var(--bg));
    border-bottom: 1px solid color-mix(in srgb, var(--bad) 40%, transparent);
    font-size: 14px;
  }
  .banner.connecting {
    background: var(--surface);
    border-bottom-color: var(--border);
    color: var(--muted);
  }
  .banner span {
    flex: 1;
  }
  .banner button {
    background: none;
    border: 1px solid var(--border);
    color: var(--text);
    border-radius: var(--r-sm);
    padding: 6px 12px;
    font: inherit;
  }
  footer {
    margin-top: 48px;
    text-align: center;
    color: var(--muted);
    font-family: var(--font-mono);
    font-size: 10px;
    text-transform: uppercase;
    letter-spacing: 0.18em;
    opacity: 0.7;
  }
</style>
