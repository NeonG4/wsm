<script lang="ts">
  import { push } from '../lib/push.svelte';
  import type { AlertRules, WorkstationView } from '../lib/protocol';

  /** One workstation's alert settings for this phone. */
  let { ws }: { ws: WorkstationView } = $props();

  const p = $derived(push.prefs);
  const on = $derived(!!p && !p.muted.includes(ws.info.id));
  const r = $derived(push.rulesFor(ws.info.id));
  const custom = $derived(!!p?.workstations?.[ws.info.id]);
  const noSensors = $derived(
    ws.presence === 'online' &&
      !!ws.stats &&
      !(ws.stats.temps ?? []).length &&
      !(ws.stats.gpus ?? []).some((g) => g.temperature_c != null),
  );
  const hasBattery = $derived(!ws.stats || !!ws.stats.battery);

  function num(e: Event) {
    return Number((e.currentTarget as HTMLSelectElement).value);
  }
  function set(patch: Partial<AlertRules>) {
    push.saveRules(ws.info.id, patch);
  }
</script>

{#if p && r}
  <label class="opt master">
    <input type="checkbox" checked={on} onchange={() => push.toggleMuted(ws.info.id)} />
    <span><b>Alerts for {ws.info.name}</b></span>
  </label>

  {#if on}
    <div class="rules">
      <label class="opt">
        <input type="checkbox" checked={r.offline} onchange={(e) => set({ offline: e.currentTarget.checked })} />
        <span>It goes offline <small>after 30 seconds, so quick reconnects stay quiet</small></span>
      </label>
      <label class="opt">
        <input type="checkbox" checked={r.back_online} onchange={(e) => set({ back_online: e.currentTarget.checked })} />
        <span>…and when it's back online</span>
      </label>

      <label class="opt">
        <input type="checkbox" checked={r.disk_full} onchange={(e) => set({ disk_full: e.currentTarget.checked })} />
        <span>A disk is
          <select value={r.disk_full_percent} onchange={(e) => set({ disk_full_percent: num(e) })}>
            {#each [80, 85, 90, 95, 98] as v (v)}<option value={v}>{v}%</option>{/each}
          </select> full</span>
      </label>

      {#if hasBattery}
        <label class="opt">
          <input type="checkbox" checked={r.battery_low} onchange={(e) => set({ battery_low: e.currentTarget.checked })} />
          <span>Battery drops to
            <select value={r.battery_low_percent} onchange={(e) => set({ battery_low_percent: num(e) })}>
              {#each [5, 10, 15, 20, 30] as v (v)}<option value={v}>{v}%</option>{/each}
            </select> on battery power</span>
        </label>
      {/if}

      <label class="opt">
        <input type="checkbox" checked={r.high_cpu} onchange={(e) => set({ high_cpu: e.currentTarget.checked })} />
        <span>CPU stays above
          <select value={r.high_cpu_percent} onchange={(e) => set({ high_cpu_percent: num(e) })}>
            {#each [70, 80, 90, 95] as v (v)}<option value={v}>{v}%</option>{/each}
          </select> for
          <select value={r.high_cpu_minutes} onchange={(e) => set({ high_cpu_minutes: num(e) })}>
            {#each [1, 5, 10, 15, 30] as v (v)}<option value={v}>{v} min</option>{/each}
          </select></span>
      </label>

      <label class="opt">
        <input type="checkbox" checked={r.high_mem} onchange={(e) => set({ high_mem: e.currentTarget.checked })} />
        <span>Memory stays above
          <select value={r.high_mem_percent} onchange={(e) => set({ high_mem_percent: num(e) })}>
            {#each [75, 80, 85, 90, 95] as v (v)}<option value={v}>{v}%</option>{/each}
          </select> for
          <select value={r.high_mem_minutes} onchange={(e) => set({ high_mem_minutes: num(e) })}>
            {#each [1, 2, 5, 10, 15] as v (v)}<option value={v}>{v} min</option>{/each}
          </select></span>
      </label>

      <label class="opt">
        <input type="checkbox" checked={r.high_temp} onchange={(e) => set({ high_temp: e.currentTarget.checked })} />
        <span>Any sensor (CPU, board or GPU) stays at
          <select value={r.high_temp_c} onchange={(e) => set({ high_temp_c: num(e) })}>
            {#each [70, 75, 80, 85, 90, 95, 100, 105] as v (v)}<option value={v}>{v} °C</option>{/each}
          </select> for
          <select value={r.high_temp_minutes} onchange={(e) => set({ high_temp_minutes: num(e) })}>
            {#each [1, 2, 5, 10] as v (v)}<option value={v}>{v} min</option>{/each}
          </select>
          {#if noSensors}<small>{ws.info.name} doesn't report any temperatures, so this can't fire.</small>{/if}</span>
      </label>

      <label class="opt">
        <input type="checkbox" checked={r.messages} onchange={(e) => set({ messages: e.currentTarget.checked })} />
        <span>It sends a message <small>from <code>wsm notify</code> or <code>wsm done -- &lt;command&gt;</code></small></span>
      </label>
    </div>
    {#if custom}
      <button class="link" onclick={() => push.resetRules(ws.info.id)}>Reset to the standard alerts</button>
    {/if}
  {/if}
{/if}

<style>
  .opt {
    display: flex;
    align-items: flex-start;
    gap: 10px;
    font-size: 15px;
    line-height: 1.5;
  }
  .opt input[type='checkbox'] {
    width: 20px;
    height: 20px;
    margin: 2px 0 0;
    flex-shrink: 0;
    accent-color: var(--accent);
  }
  .opt small {
    display: block;
    color: var(--muted);
    font-size: 13px;
  }
  .rules {
    display: grid;
    gap: 10px;
    padding-left: 12px;
    border-left: 2px solid var(--border);
    margin-left: 9px;
  }
  select {
    font: inherit;
    font-size: 15px;
    color: var(--text);
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    padding: 2px 6px;
  }
  code {
    font-size: 12px;
  }
  .link {
    font: inherit;
    font-size: 13px;
    background: none;
    border: 0;
    padding: 0;
    color: var(--accent);
    justify-self: start;
    text-align: left;
  }
</style>
