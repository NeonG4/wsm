<script lang="ts">
  import { hub, PairError } from '../lib/hub.svelte';
  import { isIos, isStandalone } from '../lib/settings';
  import { codeChars, formatCode, isCompleteCode } from '../lib/pairingCode';

  // Prefilled from a `wsm pair` QR link: #/pair?hub=...&code=...
  let { initialHub = '', initialCode = '' }: { initialHub?: string; initialCode?: string } = $props();

  const isDevServer = location.hostname === 'localhost' || location.hostname === '127.0.0.1';
  // svelte-ignore state_referenced_locally
  let hubUrl = $state(initialHub || hub.settings.hubUrl);
  // svelte-ignore state_referenced_locally
  let code = $state(formatCode(initialCode));
  let deviceName = $state(isIos() ? 'iPhone' : 'Phone');
  let busy = $state(false);
  let error = $state<string | null>(null);

  const needsInstall = isIos() && !isStandalone();
  const canSubmit = $derived(!busy && isCompleteCode(code) && (isDevServer || hubUrl.trim().length > 0));

  /** Input mask: drop anything that can't be in a code, and keep the caret where it was. */
  function maskCode(e: Event & { currentTarget: HTMLInputElement }) {
    const el = e.currentTarget;
    const caret = el.selectionStart ?? el.value.length;
    const validBeforeCaret = codeChars(el.value.slice(0, caret)).length;
    code = formatCode(el.value);
    el.value = code;
    const pos = Math.min(code.length, validBeforeCaret + (validBeforeCaret > 4 ? 1 : 0));
    el.setSelectionRange(pos, pos);
  }

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    busy = true;
    error = null;
    try {
      await hub.pair(hubUrl, code, deviceName);
      location.hash = '#/';
    } catch (err) {
      error = err instanceof PairError ? err.message : 'Something went wrong while pairing.';
    } finally {
      busy = false;
    }
  }
</script>

<header>
  <h1>Pair this phone</h1>
  <p class="lead">Connect to the hub running on your primary workstation.</p>
</header>

{#if hub.notice}
  <p class="notice">{hub.notice}</p>
{/if}

{#if needsInstall}
  <section class="install">
    <strong>Install the app first</strong>
    <p>
      The Home Screen app keeps its own storage, separate from Safari, and only the Home Screen app
      can receive notifications later. So:
    </p>
    <ol>
      <li>Tap <b>Share</b> <span aria-hidden="true">⬆︎</span>, then <b>Add to Home Screen</b>.</li>
      <li>Open <b>Workstations</b> from your Home Screen.</li>
      <li>Enter the hub address and code shown below.</li>
    </ol>
  </section>
{/if}

<form onsubmit={submit}>
  {#if !isDevServer || hubUrl}
    <label>
      <span>Hub address</span>
      <input
        bind:value={hubUrl}
        placeholder="desk.tail1234.ts.net"
        autocapitalize="off"
        autocorrect="off"
        spellcheck="false"
        inputmode="url"
      />
    </label>
  {/if}
  <label>
    <span>Pairing code</span>
    <input
      value={code}
      oninput={maskCode}
      placeholder="ABCD-EFGH"
      autocapitalize="characters"
      autocorrect="off"
      autocomplete="off"
      spellcheck="false"
      enterkeyhint="go"
      aria-describedby="code-hint"
      class="code"
    />
    <small id="code-hint">8 letters and digits. Never contains 0, O, 1 or I.</small>
  </label>
  <label>
    <span>Name for this phone</span>
    <input bind:value={deviceName} maxlength="64" />
  </label>

  {#if error}
    <p class="error" role="alert">{error}</p>
  {/if}

  <button type="submit" disabled={!canSubmit}>{busy ? 'Pairing…' : needsInstall ? 'Pair in Safari anyway' : 'Pair'}</button>
</form>

<p class="help">
  No code? On the primary workstation run <code>wsm pair</code>. It prints a QR code you can scan with
  the camera. Codes expire after 10 minutes and work once. This phone needs Tailscale switched on.
</p>

<style>
  header {
    margin: 8px 0 16px;
  }
  h1 {
    font-size: 22px;
    margin: 0;
  }
  .lead {
    color: var(--muted);
    margin: 6px 0 0;
  }
  form {
    display: grid;
    gap: 14px;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: var(--r-lg);
    padding: 16px;
  }
  label {
    display: grid;
    gap: 6px;
  }
  label span,
  label small {
    font-size: 13px;
    color: var(--muted);
  }
  input {
    font: inherit;
    font-size: 17px; /* 16px+ stops iOS zooming into the field */
    color: var(--text);
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--r-md);
    padding: 12px;
    width: 100%;
  }
  input:focus {
    outline: 2px solid var(--accent);
    outline-offset: -1px;
  }
  input.code {
    font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
    letter-spacing: 0.1em;
    text-transform: uppercase;
  }
  button {
    font: inherit;
    font-size: 17px;
    font-weight: 600;
    background: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
    border: 0;
    border-radius: var(--r-md);
    padding: 13px;
  }
  button:disabled {
    opacity: 0.5;
  }
  .error {
    margin: 0;
    color: var(--bad);
    font-size: 14px;
  }
  .notice {
    background: color-mix(in srgb, var(--warn) 15%, var(--bg));
    border: 1px solid color-mix(in srgb, var(--warn) 40%, transparent);
    border-radius: var(--r-md);
    padding: 10px 12px;
    font-size: 14px;
  }
  .install {
    background: var(--accent-soft);
    border: 1px solid color-mix(in srgb, var(--accent) 40%, transparent);
    border-radius: var(--r-lg);
    padding: 14px 16px;
    margin-bottom: 14px;
    font-size: 14px;
  }
  .install p {
    margin: 6px 0;
    color: var(--muted);
  }
  .install ol {
    margin: 6px 0 0;
    padding-left: 20px;
    display: grid;
    gap: 4px;
  }
  .help {
    color: var(--muted);
    font-size: 13px;
    line-height: 1.5;
    margin-top: 16px;
  }
</style>
