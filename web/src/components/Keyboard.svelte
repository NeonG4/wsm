<script lang="ts">
  import { onDestroy } from 'svelte';
  import type { Modifier, Os } from '../lib/protocol';
  import type { RemoteInput } from '../lib/input.svelte';

  /** A full keyboard of buttons: every key goes straight to the workstation. */
  let { input, os }: { input: RemoteInput; os: Os } = $props();

  type Shift = 'off' | 'once' | 'lock';
  let shift = $state<Shift>('off');
  let armed = $state<Modifier[]>([]);
  let lastShiftTap = 0;

  // ---------------------------------------------------------------- "Last typed"
  // The last few characters sent, so you can check them without looking at the computer.
  // It can hold a password, so it clears itself after a short pause and can be masked.
  const TYPED_MAX = 5;
  const TYPED_CLEAR_MS = 10_000;
  const HIDE_KEY = 'wsm.hideTyped';
  let typedChars = $state<string[]>([]);
  let hideTyped = $state(readFlag(HIDE_KEY));
  let typedTimer: ReturnType<typeof setTimeout> | null = null;

  function readFlag(key: string): boolean {
    try {
      return localStorage.getItem(key) === '1';
    } catch {
      return false;
    }
  }

  function toggleHideTyped() {
    hideTyped = !hideTyped;
    try {
      localStorage.setItem(HIDE_KEY, hideTyped ? '1' : '0');
    } catch {
      // Private mode: the choice just isn't remembered.
    }
  }

  function touchTyped() {
    if (typedTimer) clearTimeout(typedTimer);
    typedTimer = setTimeout(() => (typedChars = []), TYPED_CLEAR_MS);
  }

  /** Visible stand-ins for characters you can't see. */
  function shown(c: string): string {
    return c === ' ' ? '␣' : c === '\n' ? '⏎' : c === '\t' ? '⇥' : c;
  }

  function addTyped(text: string) {
    typedChars = [...typedChars, ...[...text].map(shown)].slice(-TYPED_MAX);
    touchTyped();
  }

  /** Backspace takes the last character off, like it does on the computer. */
  function eraseTyped() {
    typedChars = typedChars.slice(0, -1);
    touchTyped();
  }

  const status = $derived(
    input.state === 'ready' ? null : input.state === 'connecting' ? 'Connecting…' : 'Not connected — press a key to reconnect',
  );

  // ---------------------------------------------------------------- phone keyboard
  // Type with the phone's own keyboard: dictation, autocorrect and normal typing speed.
  /** Characters per text event; the agent accepts up to 2000 bytes, and a character can be 4. */
  const CHUNK = 400;
  let draft = $state('');

  function sendDraft(e: SubmitEvent, enter = false) {
    e.preventDefault();
    const chars = [...draft];
    for (let i = 0; i < chars.length; i += CHUNK) {
      input.send({ type: 'text', text: chars.slice(i, i + CHUNK).join('') });
    }
    if (draft) addTyped(draft);
    if (enter) {
      input.send({ type: 'key', key: 'enter', modifiers: [] });
      addTyped('\n');
    }
    draft = '';
  }

  // ---------------------------------------------------------------- hold to repeat
  const REPEATS = new Set(['backspace', 'delete', 'left', 'right', 'up', 'down', 'page_up', 'page_down']);
  const REPEAT_DELAY = 400;
  const REPEAT_MS = 70;
  /** The key being held; `fired` means it already repeated, so the click on release is eaten. */
  let held: { timer: ReturnType<typeof setTimeout> | null; x: number; y: number; fired: boolean } | null = null;

  function holdStart(e: PointerEvent, k: Key) {
    holdStop();
    held = null;
    if (!('name' in k) || !REPEATS.has(k.name)) return;
    const h = { timer: null as ReturnType<typeof setTimeout> | null, x: e.clientX, y: e.clientY, fired: false };
    const tick = () => {
      h.fired = true;
      sendKey(k);
      h.timer = setTimeout(tick, REPEAT_MS);
    };
    h.timer = setTimeout(tick, REPEAT_DELAY);
    held = h;
  }

  function holdMove(e: PointerEvent) {
    // A finger sliding away is a swipe or a mistake, not a hold.
    if (held && Math.hypot(e.clientX - held.x, e.clientY - held.y) > 10) holdStop();
  }

  function holdStop() {
    if (held?.timer) clearTimeout(held.timer);
    if (held) held.timer = null;
  }

  function tap(k: Key) {
    const repeated = held?.fired;
    held = null;
    if (repeated) {
      afterKey();
      return;
    }
    press(k);
  }

  onDestroy(() => {
    holdStop();
    if (typedTimer) clearTimeout(typedTimer);
  });

  const mac = $derived(os === 'macos');
  const MOD_LABEL = $derived<Record<Modifier, string>>({
    ctrl: mac ? '⌃' : 'Ctrl',
    alt: mac ? '⌥' : 'Alt',
    shift: '⇧',
    meta: mac ? '⌘' : os === 'windows' ? 'Win' : 'Super',
  });

  // A key: printable (base / shifted character) or named (with a label), and its width.
  type Key =
    | { c: string; s: string; w?: number }
    | { name: string; label: string; w?: number }
    | { mod: Modifier; w?: number }
    | { shiftKey: true; w?: number }
    | { caps: true; w?: number };

  const ch = (c: string, s: string, w?: number): Key => ({ c, s, w });
  const letters = (row: string) => [...row].map((c) => ch(c, c.toUpperCase()));
  const named = (name: string, label: string, w?: number): Key => ({ name, label, w });

  const FN: Key[] = [named('escape', 'Esc', 1.2), ...Array.from({ length: 12 }, (_, i) => named(`f${i + 1}`, `F${i + 1}`))];
  const ROWS: Key[][] = [
    [
      ch('`', '~'), ch('1', '!'), ch('2', '@'), ch('3', '#'), ch('4', '$'), ch('5', '%'), ch('6', '^'),
      ch('7', '&'), ch('8', '*'), ch('9', '('), ch('0', ')'), ch('-', '_'), ch('=', '+'), named('backspace', '⌫', 1.6),
    ],
    [named('tab', 'Tab', 1.5), ...letters('qwertyuiop'), ch('[', '{'), ch(']', '}'), ch('\\', '|', 1.1)],
    [{ caps: true, w: 1.8 }, ...letters('asdfghjkl'), ch(';', ':'), ch("'", '"'), named('enter', '⏎', 1.8)],
    [{ shiftKey: true, w: 2.3 }, ...letters('zxcvbnm'), ch(',', '<'), ch('.', '>'), ch('/', '?'), { shiftKey: true, w: 2.3 }],
    [{ mod: 'ctrl', w: 1.3 }, { mod: 'meta', w: 1.3 }, { mod: 'alt', w: 1.3 }, named('space', '', 6), { mod: 'alt', w: 1.3 }, { mod: 'ctrl', w: 1.3 }],
  ];
  const NAV: Key[] = [
    named('insert', 'Ins'), named('delete', 'Del'), named('home', 'Home'), named('end', 'End'),
    named('page_up', 'PgUp'), named('page_down', 'PgDn'), named('print_screen', 'PrtSc'),
  ];
  const ARROWS: Key[] = [named('left', '←'), named('up', '↑'), named('down', '↓'), named('right', '→')];

  const shifted = $derived(shift !== 'off');

  function mods(): Modifier[] {
    return shifted ? [...armed, 'shift'] : [...armed];
  }

  /** One-shot modifiers let go after the next key; a locked Shift stays. */
  function afterKey() {
    armed = [];
    if (shift === 'once') shift = 'off';
    // Only two Shift taps in a row are a double-tap (Shift, letter, Shift is not).
    lastShiftTap = 0;
  }

  function press(k: Key) {
    if ('mod' in k) {
      const m = k.mod;
      armed = armed.includes(m) ? armed.filter((a) => a !== m) : [...armed, m];
      return;
    }
    if ('shiftKey' in k) {
      // Tap = next key only; double-tap = stays on (like a phone keyboard).
      const now = Date.now();
      shift = shift === 'off' ? (now - lastShiftTap < 350 ? 'lock' : 'once') : shift === 'once' && now - lastShiftTap < 350 ? 'lock' : 'off';
      lastShiftTap = now;
      return;
    }
    if ('caps' in k) {
      shift = shift === 'lock' ? 'off' : 'lock';
      return;
    }
    sendKey(k);
    afterKey();
  }

  /** Send a character or named key with whatever modifiers are on (they stay on). */
  function sendKey(k: Key) {
    if ('c' in k) {
      if (armed.length) {
        // A shortcut (Ctrl+C…): the key itself, with the modifiers held.
        input.send({ type: 'key', key: k.c, modifiers: mods() });
      } else {
        // Plain typing: send the character, so it comes out right on any keyboard layout.
        const text = shifted ? k.s : k.c;
        input.send({ type: 'text', text });
        addTyped(text);
      }
    } else if ('name' in k) {
      input.send({ type: 'key', key: k.name, modifiers: mods() });
      if (armed.length) return; // a shortcut, not typing
      if (k.name === 'enter') addTyped('\n');
      else if (k.name === 'tab') addTyped('\t');
      else if (k.name === 'space') addTyped(' ');
      else if (k.name === 'backspace') eraseTyped();
    }
  }

  /** A modifier with nothing else: tap the Windows key, for instance. */
  function tapModifiers() {
    if (!armed.length) return;
    input.send({ type: 'key', key: '', modifiers: armed });
    afterKey();
  }

  /** A combo plus whatever is armed (Shift + Alt+Tab goes backwards), then let go like a key. */
  function sendCombo(key: string, m: Modifier[]) {
    const all = [...new Set([...m, ...mods()])];
    input.send({ type: 'key', key, modifiers: all });
    afterKey();
  }

  function label(k: Key): string {
    if ('mod' in k) return MOD_LABEL[k.mod];
    if ('shiftKey' in k) return shift === 'lock' ? '⇪' : '⇧';
    if ('caps' in k) return 'Caps';
    if ('c' in k) return shifted ? k.s : k.c;
    return k.label;
  }

  function on(k: Key): boolean {
    if ('mod' in k) return armed.includes(k.mod);
    if ('shiftKey' in k) return shifted;
    if ('caps' in k) return shift === 'lock';
    return false;
  }

  function aria(k: Key): string {
    if ('name' in k) return k.name.replace('_', ' ');
    if ('c' in k) return shifted ? k.s : k.c;
    return label(k);
  }

  type Combo = [label: string, key: string, mods: Modifier[]];
  const COMBOS: Combo[] = $derived(
    mac
      ? [['⌘ Tab', 'tab', ['meta']], ['Spotlight', 'space', ['meta']], ['⌘ C', 'c', ['meta']], ['⌘ V', 'v', ['meta']], ['⌘ Z', 'z', ['meta']], ['⌘ W', 'w', ['meta']]]
      : [
          ['Alt+Tab', 'tab', ['alt']],
          ...(os === 'windows' ? ([['Show desktop', 'd', ['meta']]] as Combo[]) : []),
          ['Copy', 'c', ['ctrl']],
          ['Paste', 'v', ['ctrl']],
          ['Undo', 'z', ['ctrl']],
          ['Alt+F4', 'f4', ['alt']],
          ...(os === 'windows' ? ([['Task Manager', 'escape', ['ctrl', 'shift']]] as Combo[]) : []),
        ],
  );
</script>

<div class="kb" role="group" aria-label="Keyboard">
  <div class="typed-display" aria-live="polite">
    {#if status}
      <span class="typed-label status">{status}</span>
    {:else}
      <span class="typed-label">Last typed</span>
      {#if typedChars.length}
        <span class="typed-chars">{hideTyped ? '•'.repeat(typedChars.length) : typedChars.join('')}</span>
      {:else}
        <span class="typed-empty">—</span>
      {/if}
    {/if}
    <button class="hide" onclick={toggleHideTyped} aria-pressed={hideTyped} aria-label={hideTyped ? 'Show typed characters' : 'Hide typed characters'}>
      {hideTyped ? 'Show' : 'Hide'}
    </button>
  </div>

  <form class="send" onsubmit={(e) => sendDraft(e)}>
    <input
      bind:value={draft}
      placeholder="Type or dictate with your phone…"
      enterkeyhint="send"
      aria-label="Text to send"
    />
    <button type="submit" disabled={!draft}>Send</button>
    <button type="button" onclick={(e) => sendDraft(e as unknown as SubmitEvent, true)} aria-label="Send and press Enter">⏎</button>
  </form>

  <div class="row fn">
    {#each FN as k, i (i)}
      <button style:flex={k.w ?? 1} onclick={() => tap(k)} aria-label={aria(k)}>{label(k)}</button>
    {/each}
  </div>
  {#each ROWS as row, r (r)}
    <div class="row">
      {#each row as k, i (i)}
        <button
          style:flex={k.w ?? 1}
          class:mod={'mod' in k || 'shiftKey' in k || 'caps' in k}
          class:on={on(k)}
          class:space={'name' in k && k.name === 'space'}
          aria-pressed={'mod' in k || 'shiftKey' in k || 'caps' in k ? on(k) : undefined}
          onpointerdown={(e) => holdStart(e, k)}
          onpointermove={holdMove}
          onpointerup={holdStop}
          onpointercancel={holdStop}
          onclick={() => tap(k)}
          aria-label={aria(k)}>{label(k)}</button
        >
      {/each}
    </div>
  {/each}
  <div class="row nav">
    {#each NAV as k, i (i)}
      {#if os !== 'macos' || !('name' in k) || (k.name !== 'insert' && k.name !== 'print_screen')}
        <button
          style:flex={1}
          onpointerdown={(e) => holdStart(e, k)}
          onpointermove={holdMove}
          onpointerup={holdStop}
          onpointercancel={holdStop}
          onclick={() => tap(k)}
          aria-label={aria(k)}>{label(k)}</button
        >
      {/if}
    {/each}
  </div>
  <div class="row nav">
    {#if armed.length}
      <button style:flex={2} class="mod on" onclick={tapModifiers}>Press {armed.map((m) => MOD_LABEL[m]).join('+')}</button>
    {/if}
    {#each ARROWS as k, i (i)}
      <button
        style:flex={1}
        onpointerdown={(e) => holdStart(e, k)}
        onpointermove={holdMove}
        onpointerup={holdStop}
        onpointercancel={holdStop}
        onclick={() => tap(k)}
        aria-label={aria(k)}>{label(k)}</button
      >
    {/each}
  </div>
  <div class="combos">
    {#each COMBOS as [text, key, m] (text)}
      <button onclick={() => sendCombo(key, m)}>{text}</button>
    {/each}
  </div>
</div>

<style>
  .kb {
    display: grid;
    gap: 5px;
    user-select: none;
    -webkit-user-select: none;
  }
  .row {
    display: flex;
    gap: 4px;
  }
  button {
    font: inherit;
    font-size: 14px;
    min-width: 0;
    height: 40px;
    padding: 0 2px;
    color: var(--text);
    background: var(--surface-active);
    border: 1px solid var(--border);
    border-bottom-width: 2px;
    border-radius: 7px;
    touch-action: manipulation;
    -webkit-tap-highlight-color: transparent;
    overflow: hidden;
    white-space: nowrap;
  }
  button:active {
    background: var(--border);
    transform: translateY(1px);
  }
  .fn button {
    height: 30px;
    font-size: 11px;
    color: var(--muted);
  }
  .nav button {
    height: 34px;
    font-size: 12px;
  }
  .mod {
    font-size: 12px;
    color: var(--muted);
  }
  .on {
    background: var(--accent-soft);
    border-color: var(--accent);
    color: var(--accent);
  }
  .combos {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    margin-top: 4px;
  }
  .combos button {
    flex: 1 0 auto;
    height: 34px;
    padding: 0 10px;
    font-size: 13px;
  }

  .typed-display {
    display: flex;
    align-items: center;
    gap: 8px;
    min-height: 44px;
    padding: 4px 4px 4px 12px;
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    font-size: 14px;
  }

  .typed-label {
    color: var(--muted);
    font-size: 12px;
    white-space: nowrap;
  }

  .typed-chars {
    flex: 1;
    min-width: 0;
    font-family: monospace;
    font-size: 15px;
    color: var(--accent);
    font-weight: 500;
    letter-spacing: 0.3em;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: pre;
  }

  .typed-empty {
    flex: 1;
    color: var(--muted);
  }

  .typed-label.status {
    flex: 1;
    color: var(--warn, var(--muted));
    font-size: 13px;
  }

  .typed-display .hide {
    flex: none;
    height: 32px;
    padding: 0 10px;
    font-size: 12px;
    color: var(--muted);
  }

  .send {
    display: flex;
    gap: 6px;
  }

  .send input {
    flex: 1;
    min-width: 0;
    height: 40px;
    padding: 0 10px;
    font: inherit;
    font-size: 16px; /* 16px stops iOS zooming the page on focus */
    color: var(--text);
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
  }

  .send button {
    flex: none;
    padding: 0 14px;
  }

  .send button:disabled {
    opacity: 0.5;
  }

  @media (min-width: 560px) {
    button {
      height: 44px;
      font-size: 15px;
    }
  }
</style>
