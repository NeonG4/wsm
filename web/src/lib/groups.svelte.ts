// Workstation groups ("Desks", "Servers"): kept by the hub, shared by every phone.

import { hub } from './hub.svelte';
import type { Group } from './protocol';

class Groups {
  list = $state<Group[]>([]);
  /** The home screen's filter: a group id, or null for all. */
  selected = $state<string | null>(null);

  async refresh() {
    try {
      this.list = await hub.api<Group[]>('/api/groups');
      if (this.selected && !this.list.some((g) => g.id === this.selected)) this.selected = null;
    } catch {
      // Older hub: no groups.
    }
  }

  async save(next: Group[]) {
    this.list = await hub.api<Group[]>('/api/groups', {
      method: 'PUT',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(next),
    });
  }

  get current(): Group | null {
    return this.list.find((g) => g.id === this.selected) ?? null;
  }
}

export const groups = new Groups();
