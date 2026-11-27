<script lang="ts">
  import { onMount } from 'svelte';
  import { ApiError, hub } from '../lib/hub.svelte';
  import type { ApiKey } from '../lib/protocol';

  let keys = $state<ApiKey[] | null>(null);
  let error = $state<string | null>(null);
  let name = $state('Siri');
  let allowRisky = $state(false);
  let creating = $state(false);
  let fresh = $state<{ name: string; token: string } | null>(null);
  let copied = $state<string | null>(null);
  let confirmRevoke = $state<string | null>(null);
  let assistant = $state(false);

  // Recipe builder
  let pickWs = $state('');
  let pickAction = $state('lock');

  const ACTIONS: [string, string][] = [
    ['status', 'Tell me how it’s doing'],
    ['lock', 'Lock'],
    ['display_off', 'Display off'],
    ['play_pause', 'Play / pause'],
    ['next', 'Next track'],
    ['mute', 'Mute / unmute'],
    ['sleep', 'Sleep'],
    ['restart', 'Restart'],
    ['shutdown', 'Shut down'],
    ['cancel_shutdown', 'Cancel shutdown'],
    ['wake', 'Wake'],
  ];

  const base = $derived((hub.settings.hubUrl || location.origin).replace(/\/$/, ''));
  const slug = (s: string) => s.toLowerCase().replace(/[^a-z0-9]+/g, '');
  const target = $derived(hub.workstations.find((w) => w.info.id === pickWs) ?? hub.workstations[0]);
  const actionUrl = $derived(
    target ? (pickAction === 'status' ? `${base}/api/s/${slug(target.info.name)}` : `${base}/api/s/${slug(target.info.name)}/${pickAction}`) : '',
  );
  const actionMethod = $derived(pickAction === 'status' ? 'GET' : 'POST');
  const actionLabel = $derived(ACTIONS.find(([a]) => a === pickAction)?.[1] ?? pickAction);

  onMount(async () => {
    try {
      keys = await hub.api<ApiKey[]>('/api/keys');
    } catch (e) {
      error = e instanceof ApiError && e.status === 404 ? 'Update the hub to use Shortcuts.' : 'Couldn’t load Shortcuts keys.';
    }
    try {
      assistant = (await hub.api<{ enabled: boolean }>('/api/assistant')).enabled;
    } catch {
      assistant = false;
    }
  });

  async function create(e: SubmitEvent) {
    e.preventDefault();
    creating = true;
    error = null;
    try {
      const made = await hub.api<{ key: ApiKey; token: string }>('/api/keys', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ name: name.trim() || 'Shortcuts', allow_risky: allowRisky }),
      });
      keys = [...(keys ?? []), made.key];
      fresh = { name: made.key.name, token: made.token };
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t make a key.';
    } finally {
      creating = false;
    }
  }

  async function revoke(id: string) {
    try {
      await hub.api(`/api/keys/${encodeURIComponent(id)}`, { method: 'DELETE' });
      keys = (keys ?? []).filter((k) => k.id !== id);
      if (fresh && !keys.some((k) => k.name === fresh!.name)) fresh = null;
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t revoke it.';
    } finally {
      confirmRevoke = null;
    }
  }

  async function copy(what: string, text: string) {
    try {
      await navigator.clipboard.writeText(text);
      copied = what;
      setTimeout(() => copied === what && (copied = null), 2000);
    } catch {
      error = 'This phone didn’t allow copying; press and hold the text to copy it.';
    }
  }

  function ago(ms: number | null) {
    if (!ms) return 'never used';
    const s = (Date.now() - ms) / 1000;
    if (s < 3600) return 'used just now';
    if (s < 86400) return `used ${Math.floor(s / 3600)} h ago`;
    return `used ${Math.floor(s / 86400)} d ago`;
  }
</script>

<section class="panel">
  <strong>Siri &amp; Shortcuts</strong>
  <p class="muted">
    A Shortcuts key lets the Shortcuts app (and Siri) talk to your hub without this app open. Your iPhone still needs
    Tailscale on: turn on <b>VPN On Demand</b> in the Tailscale app so Siri can always reach the hub.
  </p>

  {#if error}<p class="error">{error}</p>{/if}

  {#if keys}
    {#each keys as k (k.id)}
      <div class="key">
        <div class="grow">
          <b>{k.name}</b>
          <span class="muted small">{k.allow_risky ? 'Can do risky actions' : 'No risky actions'} · {ago(k.last_used_ms)}</span>
        </div>
        {#if confirmRevoke === k.id}
          <button class="danger" onclick={() => revoke(k.id)}>Revoke</button>
          <button onclick={() => (confirmRevoke = null)}>Cancel</button>
        {:else}
          <button onclick={() => (confirmRevoke = k.id)}>Revoke</button>
        {/if}
      </div>
    {/each}
  {/if}

  {#if fresh}
    <div class="fresh">
      <p><b>Your new key “{fresh.name}”.</b> Copy it now: it won’t be shown again.</p>
      <code class="token">{fresh.token}</code>
      <button class="primary" onclick={() => copy('token', `Bearer ${fresh!.token}`)}>
        {copied === 'token' ? 'Copied' : 'Copy “Bearer …” for the Authorization header'}
      </button>
    </div>
  {/if}

  <form class="new" onsubmit={create}>
    <input bind:value={name} maxlength="64" aria-label="Key name" placeholder="Key name, e.g. Siri" />
    <label class="opt">
      <input type="checkbox" bind:checked={allowRisky} />
      <span>Allow risky actions <small>shut down, restart, run commands… without Face ID (needs Face ID to set up)</small></span>
    </label>
    <button type="submit" disabled={creating}>{creating ? 'Making…' : 'Make a Shortcuts key'}</button>
  </form>
</section>

{#if hub.workstations.length}
  <section class="panel">
    <strong>Make a shortcut</strong>
    <div class="row">
      <select bind:value={pickWs} aria-label="Workstation">
        {#each hub.workstations as w (w.info.id)}<option value={w.info.id}>{w.info.name}</option>{/each}
      </select>
      <select bind:value={pickAction} aria-label="Action">
        {#each ACTIONS as [a, label] (a)}<option value={a}>{label}</option>{/each}
      </select>
    </div>
    <ol class="steps">
      <li>In the <b>Shortcuts</b> app tap <b>+</b>, then add the action <b>Get Contents of URL</b>.</li>
      <li>
        URL:
        <button class="link mono" onclick={() => copy('url', actionUrl)}>{actionUrl}</button>
        {#if copied === 'url'}<span class="ok small">Copied</span>{/if}
      </li>
      <li>Tap ⓘ / Show More: <b>Method {actionMethod}</b>. Under <b>Headers</b> add <code>Authorization</code> with your key’s <code>Bearer …</code> value.</li>
      <li>Add the action <b>Speak Text</b> (it reads out the answer, e.g. “Locked {target?.info.name}.”).</li>
      <li>Name the shortcut, e.g. “{actionLabel} {target?.info.name}”. Then say “Hey Siri, {actionLabel.toLowerCase()} {target?.info.name}”.</li>
    </ol>
    <p class="muted small">
      Shut down / restart take <code>?minutes=10</code>; volume is <code>…/volume?percent=30</code>. Saved commands:
      <code>…/run/Backup</code>.
    </p>
  </section>

  <section class="panel">
    <strong>“Hey Siri, ask {hub.workstations.find((w) => w.info.is_primary)?.info.name ?? 'Thunderbolt'}”</strong>
    {#if !assistant}
      <p class="muted">
        Talk to Claude about your workstations. First install Claude Code on the primary workstation and sign in, turn
        Claude on in its settings page (tray icon → Open settings → Assistant), and tick what Claude may do in each
        workstation’s Claude columns.
      </p>
    {/if}
    <ol class="steps">
      <li>New shortcut. Add <b>Repeat</b> (10 times): everything below goes inside it, so you can keep talking.</li>
      <li>Add <b>Dictate Text</b>, then <b>If</b> <b>Dictated Text</b> <b>does not have any value</b> → <b>Stop This Shortcut</b> (stay quiet to end the conversation).</li>
      <li>
        Add <b>Get Contents of URL</b>:
        <button class="link mono" onclick={() => copy('ask', `${base}/api/assistant?format=text`)}>{base}/api/assistant?format=text</button>
        {#if copied === 'ask'}<span class="ok small">Copied</span>{/if}
      </li>
      <li><b>Method POST</b>, header <code>Authorization</code> = your <code>Bearer …</code> key, <b>Request Body JSON</b> with a field <code>text</code> set to <b>Dictated Text</b>.</li>
      <li>Add <b>Speak Text</b> with <b>Contents of URL</b>.</li>
      <li>Name it “Ask {hub.workstations.find((w) => w.info.is_primary)?.info.name ?? 'Thunderbolt'}”.</li>
    </ol>
    <p class="muted small">
      <b>Risky things ask first.</b> Shutting down, sleeping, ending processes, services, saved commands and saving files wait
      for your OK: Siri asks “Should I …? Say yes or no.”, and because the shortcut keeps listening you just answer
      <b>yes</b> or <b>no</b>. Answering by voice needs <b>Allow risky actions</b> on the Shortcuts key you use above;
      without it, Siri sends a notification and you tap <b>Confirm</b> on the home screen. You can turn asking off for a
      workstation on its settings page (“Ask before Claude does risky things here”).
    </p>
    <p class="muted small">
      <b>It remembers:</b> ask again within 15 minutes and Claude knows what you just talked about (“and the other one?”).
      Say “start over” for a fresh conversation. Bigger jobs (“find patterns in my CPU this week”) run as an
      <b>agent</b> on the home screen; you get a notification when it’s done.
    </p>
    <p class="muted small">Claude can only use what you ticked in the Claude columns, and every action shows up in the activity log.</p>
  </section>
{/if}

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
  .muted {
    color: var(--muted);
    font-size: 14px;
    margin: 0;
  }
  .small {
    font-size: 12px;
  }
  .error {
    color: var(--bad);
    font-size: 14px;
    margin: 0;
  }
  .ok {
    color: var(--ok);
  }
  button,
  select,
  input:not([type='checkbox']) {
    font: inherit;
    font-size: 15px;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 9px 12px;
  }
  input:not([type='checkbox']),
  select {
    background: var(--bg);
    font-size: 16px;
    min-width: 0;
  }
  .primary {
    background: var(--accent);
    border-color: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
    font-weight: 600;
  }
  .danger {
    color: var(--bad);
  }
  .key {
    display: flex;
    align-items: center;
    gap: 8px;
    padding-top: 8px;
    border-top: 1px solid var(--border);
  }
  .grow {
    flex: 1;
    display: grid;
    min-width: 0;
  }
  .fresh {
    display: grid;
    gap: 8px;
    padding: 12px;
    border-radius: var(--r-md);
    background: var(--accent-soft);
  }
  .fresh p {
    margin: 0;
    font-size: 14px;
  }
  .token {
    font-size: 12px;
    word-break: break-all;
    user-select: all;
    -webkit-user-select: all;
  }
  .new {
    display: grid;
    gap: 8px;
  }
  .opt {
    display: flex;
    gap: 10px;
    align-items: flex-start;
    font-size: 14px;
  }
  .opt small {
    display: block;
    color: var(--muted);
  }
  .row {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 8px;
  }
  .steps {
    margin: 0;
    padding-left: 20px;
    display: grid;
    gap: 6px;
    font-size: 14px;
  }
  .link {
    background: none;
    border: 0;
    padding: 0;
    color: var(--accent);
    text-align: left;
    word-break: break-all;
    font-size: 13px;
  }
  .mono {
    font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  }
</style>
