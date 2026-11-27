<script lang="ts">
  import { onMount } from 'svelte';
  import { groups } from '../lib/groups.svelte';
  import { ApiError, hub } from '../lib/hub.svelte';
  import type { Group } from '../lib/protocol';

  /** Make and edit workstation groups (shared by every phone; Siri knows them too). */
  let draft = $state<Group[] | null>(null);
  let error = $state<string | null>(null);
  let saving = $state(false);

  onMount(() => groups.refresh());

  function edit() {
    draft = groups.list.map((g) => ({ ...g, workstation_ids: [...g.workstation_ids] }));
    if (draft.length === 0) add();
  }
  function add() {
    draft?.push({ id: '', name: '', workstation_ids: [] });
  }
  function toggle(g: Group, id: string) {
    g.workstation_ids = g.workstation_ids.includes(id) ? g.workstation_ids.filter((x) => x !== id) : [...g.workstation_ids, id];
  }
  async function save() {
    if (!draft) return;
    saving = true;
    error = null;
    try {
      await groups.save(draft.filter((g) => g.name.trim()));
      draft = null;
    } catch (e) {
      error = e instanceof ApiError ? e.message : 'Couldn’t save.';
    } finally {
      saving = false;
    }
  }
  const nameOf = (id: string) => hub.get(id)?.info.name ?? 'removed';
</script>

<section class="panel">
  <div class="head">
    <h2>Groups</h2>
    {#if !draft}<button class="link" onclick={edit}>{groups.list.length ? 'Edit' : 'Add a group'}</button>{/if}
  </div>
  {#if !draft}
    {#if groups.list.length === 0}
      <p class="muted">Group workstations (“Desks”, “Servers”) to filter the home screen and lock, mute or sleep them together. Siri understands them too: “Lock desks”.</p>
    {:else}
      {#each groups.list as g (g.id)}
        <p class="g"><b>{g.name}</b> <span class="muted">{g.workstation_ids.map(nameOf).join(', ') || 'empty'}</span></p>
      {/each}
    {/if}
  {:else}
    {#each draft as g, i (i)}
      <div class="edit">
        <div class="name-row">
          <input bind:value={g.name} placeholder="Group name" maxlength="40" />
          <button class="link danger" onclick={() => draft?.splice(i, 1)}>Delete</button>
        </div>
        <div class="members">
          {#each hub.workstations as w (w.info.id)}
            <label><input type="checkbox" checked={g.workstation_ids.includes(w.info.id)} onchange={() => toggle(g, w.info.id)} /> {w.info.name}</label>
          {/each}
        </div>
      </div>
    {/each}
    <button class="link" onclick={add}>+ Another group</button>
    {#if error}<p class="error">{error}</p>{/if}
    <div class="row">
      <button class="primary" onclick={save} disabled={saving}>{saving ? 'Saving…' : 'Save'}</button>
      <button onclick={() => (draft = null)}>Cancel</button>
    </div>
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
  .head {
    display: flex;
    justify-content: space-between;
    align-items: center;
  }
  h2 {
    font-size: 17px;
    margin: 0;
  }
  p {
    margin: 0;
    font-size: 14px;
  }
  .muted {
    color: var(--muted);
  }
  .g {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
  }
  .edit {
    border-top: 1px solid var(--border);
    padding-top: 10px;
    display: grid;
    gap: 8px;
  }
  .name-row {
    display: flex;
    gap: 8px;
    align-items: center;
  }
  .name-row input {
    flex: 1;
    font: inherit;
    font-size: 16px;
    color: var(--text);
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    padding: 8px 10px;
  }
  .members {
    display: flex;
    flex-wrap: wrap;
    gap: 6px 14px;
    font-size: 14px;
  }
  .members label {
    display: flex;
    align-items: center;
    gap: 6px;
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
    padding: 9px 14px;
  }
  .primary {
    background: var(--accent);
    border-color: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
    font-weight: 600;
  }
  .link {
    background: none;
    border: 0;
    padding: 2px 0;
    color: var(--accent);
    font-size: 15px;
    justify-self: start;
  }
  .link.danger {
    color: var(--bad);
  }
  .error {
    color: var(--bad);
  }
</style>
