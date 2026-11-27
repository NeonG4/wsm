<script lang="ts">
  import { onMount } from 'svelte';
  import { hub } from '../lib/hub.svelte';
  import { push } from '../lib/push.svelte';
  import AlertRulesEditor from './AlertRulesEditor.svelte';

  onMount(() => {
    push.refresh();
  });

  const p = $derived(push.prefs);
  let open = $state<string | null>(null);

  function summary(id: string) {
    if (p?.muted.includes(id)) return 'Off';
    return p?.workstations?.[id] ? 'Custom' : 'Standard';
  }
</script>

<section class="panel">
  <div class="head">
    <strong>Notifications</strong>
    {#if push.state === 'on'}<span class="badge on">On</span>{/if}
  </div>

  {#if push.state === 'needs-install'}
    <p class="muted">iPhone only sends notifications to the Home Screen app. Tap Share → <b>Add to Home Screen</b>, open it from there, pair, and turn notifications on.</p>
  {:else if push.state === 'unsupported'}
    <p class="muted">This browser can't receive push notifications.</p>
  {:else if push.state === 'denied'}
    <p class="muted">Notifications are blocked for this app. Allow them in the iPhone's Settings → Notifications → Workstations, then come back.</p>
  {:else if push.state === 'off'}
    <p class="muted">Get alerts when a workstation goes offline, a disk fills up, the battery runs low, or a process you're watching finishes.</p>
    <button class="primary" disabled={push.busy} onclick={() => push.enable()}>{push.busy ? 'Turning on…' : 'Turn on notifications'}</button>
  {:else}
    <div class="row">
      <button onclick={() => push.test()}>Send a test</button>
      <button class="quiet" disabled={push.busy} onclick={() => push.disable()}>Turn off</button>
    </div>
  {/if}
  {#if push.error}<p class="error">{push.error}</p>{/if}
</section>

{#if push.state === 'on' && p && hub.workstations.length}
  <section class="panel">
    <strong>Alerts per workstation</strong>
    <p class="muted small">Each workstation has its own alerts. You can also open them from the 🔔 on its page.</p>
    {#each hub.workstations as ws (ws.info.id)}
      <div class="ws">
        <button class="ws-row" onclick={() => (open = open === ws.info.id ? null : ws.info.id)} aria-expanded={open === ws.info.id}>
          <span>{ws.info.name}</span>
          <span class="muted small">{summary(ws.info.id)}</span>
          <span class="chev" aria-hidden="true">{open === ws.info.id ? '▾' : '▸'}</span>
        </button>
        {#if open === ws.info.id}
          <div class="editor"><AlertRulesEditor {ws} /></div>
        {/if}
      </div>
    {/each}
    <p class="muted small">To hear when a process finishes, open it in a workstation's Processes tab and tap “Notify me when it ends”, or ask Claude.</p>
  </section>
{/if}

<style>
  .ws {
    border-top: 1px solid var(--border);
  }
  .ws-row {
    width: 100%;
    display: flex;
    align-items: center;
    gap: 8px;
    background: none;
    border: 0;
    border-radius: 0;
    padding: 10px 0;
    text-align: left;
  }
  .ws-row span:first-child {
    flex: 1;
  }
  .chev {
    color: var(--muted);
  }
  .editor {
    display: grid;
    gap: 10px;
    padding: 0 0 12px;
  }
  .panel {
    background: var(--glass);
    border: 1px solid var(--line);
    border-radius: var(--r-lg);
    padding: 14px 16px;
    margin-bottom: 12px;
    display: grid;
    gap: 10px;
  }
  .head {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .badge {
    font-size: 12px;
    border-radius: 999px;
    padding: 2px 8px;
  }
  .badge.on {
    background: color-mix(in srgb, var(--ok) 20%, transparent);
    color: var(--ok);
  }
  .muted {
    color: var(--muted);
    font-size: 14px;
    margin: 0;
  }
  .small {
    font-size: 13px;
  }
  .error {
    color: var(--bad);
    font-size: 14px;
    margin: 0;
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
    padding: 10px 14px;
  }
  button.primary {
    background: var(--accent);
    border-color: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
    font-weight: 600;
  }
  button.quiet {
    color: var(--muted);
  }
</style>
