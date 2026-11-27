<script lang="ts">
  import { hub } from '../lib/hub.svelte';
  import { mesh } from '../lib/mesh.svelte';
  import { isIos, isStandalone } from '../lib/settings';
  import FaceIdSettings from './FaceIdSettings.svelte';
  import GroupsSettings from './GroupsSettings.svelte';
  import HubAddress from './HubAddress.svelte';
  import Notifications from './Notifications.svelte';
  import ShortcutsSettings from './ShortcutsSettings.svelte';

  let confirming = $state(false);

  async function unpair() {
    await hub.unpair();
    location.hash = '#/pair';
  }
</script>

<header>
  <a class="back" href="#/">‹ Workstations</a>
  <h1>Settings</h1>
</header>

<section class="panel">
  <dl>
    <dt>Hub</dt>
    <dd>{hub.settings.hubUrl || location.host}</dd>
    <dt>Connection</dt>
    <dd>{hub.status === 'online' ? 'Connected' : hub.status === 'connecting' ? 'Connecting…' : 'Unreachable'}</dd>
    <dt>Direct links</dt>
    <dd>
      {#if !mesh.info}
        Not set up (the hub hands them out once it runs the mesh)
      {:else if !Object.keys(mesh.members).length}
        None open
      {:else}
        {#each mesh.summary() as m, i (m.id)}{i ? ', ' : ''}{m.name || m.id} ({m.direct
            ? 'direct'
            : m.online
              ? `via ${m.hops ?? '?'} hop${m.hops === 1 ? '' : 's'}`
              : 'offline'}){/each}
      {/if}
    </dd>
    <dt>This phone</dt>
    <dd>{hub.settings.deviceName ?? '—'}</dd>
    <dt>Device id</dt>
    <dd class="mono">{hub.settings.deviceId ?? '—'}</dd>
  </dl>
</section>

<HubAddress />

<GroupsSettings />

<Notifications />

<FaceIdSettings />

<ShortcutsSettings />

{#if isIos() && !isStandalone()}
  <section class="panel hint">
    <strong>Tip: install the app</strong>
    <p>Tap Share, then <b>Add to Home Screen</b>. Notifications need the Home Screen app. It keeps its own storage, so you'll pair it once more.</p>
  </section>
{/if}

<section class="panel">
  {#if confirming}
    <p class="warn">Unpair this phone? You'll need a new code from <code>wsm pair</code> to reconnect.</p>
    <div class="row">
      <button class="danger" onclick={unpair}>Unpair</button>
      <button onclick={() => (confirming = false)}>Cancel</button>
    </div>
  {:else}
    <button class="danger" onclick={() => (confirming = true)}>Unpair this phone</button>
  {/if}
</section>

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
  .panel {
    background: var(--glass);
    border: 1px solid var(--line);
    border-radius: var(--r-lg);
    padding: 14px 16px;
    margin-bottom: 12px;
  }
  dl {
    display: grid;
    grid-template-columns: auto 1fr;
    gap: 10px 16px;
    margin: 0;
    font-size: 14px;
  }
  dt {
    color: var(--muted);
  }
  dd {
    margin: 0;
    text-align: right;
    overflow-wrap: anywhere;
  }
  .mono {
    font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
  }
  .hint p {
    margin: 6px 0 0;
    color: var(--muted);
    font-size: 14px;
  }
  .warn {
    margin: 0 0 12px;
    font-size: 14px;
  }
  .row {
    display: flex;
    gap: 8px;
  }
  button {
    font: inherit;
    background: none;
    color: var(--text);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 10px 14px;
  }
  button.danger {
    color: var(--bad);
    border-color: color-mix(in srgb, var(--bad) 40%, transparent);
  }
</style>
