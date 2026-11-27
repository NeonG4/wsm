<script lang="ts">
  import { onMount, onDestroy, tick } from 'svelte';
  import { ApiError, hub } from '../lib/hub.svelte';
  import type { PendingAction } from '../lib/protocol';
  import Confirmations from './Confirmations.svelte';
  import { localZone } from '../lib/schedules.svelte';
  import { isApple, loadVoices, preferredVoiceName, quality, rankedVoices, setPreferredVoice, speak } from '../lib/speech';

  type Message = { role: 'user' | 'assistant'; text: string; timestamp: number; error?: boolean };
  type Answer = { reply: string; conversation_id: string; actions: string[]; pending: PendingAction[] };

  let messages = $state<Message[]>([]);
  let inputText = $state('');
  let isRecording = $state(false);
  let isSpeaking = $state(false);
  let isBusy = $state(false);
  let showInput = $state(false);
  let conversation = $state<string | null>(null);
  let inputField = $state<HTMLTextAreaElement | null>(null);
  let messagesContainer = $state<HTMLElement | null>(null);
  let enabled = $state<boolean | null>(null);
  /** Claude's reply as it streams in, shown before the final answer lands. */
  let live = $state<{ status: string; text: string } | null>(null);
  /** What the mic has heard so far while recording. */
  let heard = $state('');
  /** A one-line problem to show under the controls (mic blocked, nothing heard...). */
  let notice = $state('');
  let speakReplies = $state(true);
  /** Voices for the picker, best first; '' means "best available". */
  let voices = $state<{ name: string; label: string }[]>([]);
  let voiceName = $state(preferredVoiceName());
  let bestQuality = $state<'premium' | 'enhanced' | 'standard' | null>(null);
  let confirmations = $state<Confirmations | null>(null);

  // Web Speech API support detection
  const SpeechRecognitionCtor: any =
    typeof window !== 'undefined' ? (window as any).SpeechRecognition || (window as any).webkitSpeechRecognition : undefined;
  const voiceSupported = !!SpeechRecognitionCtor;
  const synthesis: SpeechSynthesis | undefined = typeof window !== 'undefined' ? window.speechSynthesis : undefined;
  const synthesisSupported = !!synthesis;
  let recognition: any = null;
  let speechUnlocked = false;

  const KEY = 'wsm.voicechat.v1';

  onMount(async () => {
    try {
      const saved = JSON.parse(sessionStorage.getItem(KEY) ?? '');
      if (saved) {
        messages = saved.messages || [];
        conversation = saved.conversation || null;
        if (typeof saved.speakReplies === 'boolean') speakReplies = saved.speakReplies;
      }
    } catch {
      // Private mode: conversation isn't kept
    }
    loadVoices().then(() => {
      const ranked = rankedVoices();
      bestQuality = ranked[0] ? quality(ranked[0]) : null;
      voices = ranked.slice(0, 12).map((v) => ({
        name: v.name,
        label: `${v.name.replace(/^Microsoft |^Google /, '')}${quality(v) === 'standard' ? '' : ' ★'}`,
      }));
      if (voiceName && !ranked.some((v) => v.name === voiceName)) voiceName = '';
    });
    try {
      enabled = (await hub.api<{ enabled: boolean }>('/api/assistant')).enabled;
    } catch {
      enabled = false;
    }
    scrollToBottom();
  });

  onDestroy(() => {
    try {
      recognition?.abort();
    } catch {
      /* already stopped */
    }
    synthesis?.cancel();
  });

  // Persist conversation
  $effect(() => {
    try {
      sessionStorage.setItem(KEY, JSON.stringify({ messages: messages.slice(-40), conversation, speakReplies }));
    } catch {
      // Private mode
    }
  });

  /**
   * iOS (and some Android browsers) only let a page speak after speech was started inside a tap.
   * Replies arrive long after the tap, so speak a silent utterance during the tap to unlock it.
   */
  function unlockSpeech() {
    if (!synthesis || speechUnlocked) return;
    try {
      const u = new SpeechSynthesisUtterance(' ');
      u.volume = 0;
      synthesis.speak(u);
      speechUnlocked = true;
    } catch {
      /* not fatal */
    }
  }

  function startDictation() {
    if (!voiceSupported || isRecording) return;
    unlockSpeech();
    stopSpeaking();
    notice = '';
    heard = '';

    // A fresh recognizer each time: Safari often refuses to restart a used one.
    const rec = new SpeechRecognitionCtor();
    rec.continuous = false;
    rec.interimResults = true;
    rec.lang = navigator.language || 'en-US';
    let finalText = '';
    let interim = '';
    let failed = '';

    rec.onresult = (event: any) => {
      interim = '';
      for (let i = event.resultIndex; i < event.results.length; i++) {
        const t = event.results[i][0].transcript;
        if (event.results[i].isFinal) finalText += t;
        else interim += t;
      }
      heard = (finalText + interim).trim();
    };
    rec.onerror = (event: any) => {
      failed = event.error ?? 'unknown';
    };
    rec.onend = () => {
      isRecording = false;
      recognition = null;
      const said = (finalText + interim).trim();
      heard = '';
      if (said) {
        sendMessage(said);
      } else if (failed === 'not-allowed' || failed === 'service-not-allowed') {
        notice =
          'Speech recognition is blocked here. Allow the microphone (and Siri & Dictation on iPhone), or tap Type and use the mic on the keyboard.';
      } else if (failed === 'audio-capture') {
        notice = 'No microphone was found.';
      } else if (failed === 'network') {
        notice = 'Speech recognition needs an internet connection.';
      } else if (failed && failed !== 'aborted') {
        notice = `Couldn’t hear you (${failed}). Try again, or tap Type.`;
      } else if (failed !== 'aborted') {
        notice = 'Didn’t catch anything. Try again, speaking right after you tap.';
      }
    };

    try {
      rec.start();
      recognition = rec;
      isRecording = true;
    } catch {
      notice = 'Couldn’t start the microphone. Tap Type and use the mic on the keyboard instead.';
    }
  }

  /** Stop listening; whatever was heard so far is sent (from onend). */
  function stopDictation() {
    try {
      recognition?.stop();
    } catch {
      /* already stopped */
    }
  }

  function openTyping() {
    unlockSpeech();
    notice = '';
    showInput = true;
    setTimeout(() => inputField?.focus(), 0);
  }

  async function sendMessage(text = inputText) {
    const q = text.trim();
    if (!q || isBusy || !enabled) return;
    unlockSpeech();

    messages = [...messages, { role: 'user', text: q, timestamp: Date.now() }];
    inputText = '';
    showInput = false;
    notice = '';
    isBusy = true;
    live = { status: 'Thinking…', text: '' };
    scrollToBottom();

    let answer: Answer | null = null;
    let failed: string | null = null;
    try {
      await hub.stream(
        '/api/assistant?stream=1',
        {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            text: q,
            conversation_id: conversation,
            new_conversation: conversation === null,
            tz: localZone(),
          }),
        },
        (line) => {
          const l = line as { type: string; text?: string; message?: string } & Answer;
          if (!live) return;
          if (l.type === 'status') live.status = l.text ?? '';
          else if (l.type === 'delta') live.text += l.text ?? '';
          else if (l.type === 'reset') live.text = '';
          else if (l.type === 'answer') answer = l;
          else if (l.type === 'error') failed = l.message ?? 'Claude couldn’t answer.';
          scrollToBottom();
        },
      );
    } catch (error) {
      failed = error instanceof ApiError ? error.message : 'Failed to get response from Claude.';
    }

    const a = answer as Answer | null;
    const reply = a?.reply || live?.text || '';
    if (a) conversation = a.conversation_id;
    if (reply) {
      messages = [...messages, { role: 'assistant', text: reply, timestamp: Date.now() }];
    } else {
      messages = [
        ...messages,
        { role: 'assistant', text: failed ?? 'The answer got lost on the way. Try again.', timestamp: Date.now(), error: true },
      ];
    }
    // Clear the "working" state before speaking, so the chat never sits stuck on the dots.
    live = null;
    isBusy = false;
    scrollToBottom();
    if (reply && speakReplies) speakResponse(reply);
    await confirmations?.refresh();
  }

  function speakResponse(text: string) {
    if (!synthesis) return;
    speak(text, (on) => (isSpeaking = on));
  }

  function pickVoice(name: string) {
    voiceName = name;
    setPreferredVoice(name);
    unlockSpeech();
    speakResponse('Hi, this is how I sound.');
  }

  function stopSpeaking() {
    synthesis?.cancel();
    isSpeaking = false;
  }

  function newConversation() {
    stopSpeaking();
    messages = [];
    conversation = null;
    inputText = '';
    showInput = false;
    notice = '';
  }

  async function scrollToBottom() {
    await tick();
    if (messagesContainer) messagesContainer.scrollTop = messagesContainer.scrollHeight;
  }

  function onKeyDown(e: KeyboardEvent) {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      sendMessage();
    }
  }

  function formatTime(timestamp: number): string {
    return new Date(timestamp).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  }
</script>

{#if enabled === null}
  <div class="container">
    <div class="messages-container">
      <p class="muted">Loading…</p>
    </div>
  </div>
{:else if enabled === false}
  <div class="container">
    <div class="messages-container">
      <p class="muted">Claude isn't set up. Enable the assistant in settings on your primary workstation.</p>
    </div>
  </div>
{:else}
  <div class="container">
    <!-- Messages Display -->
    <div class="messages-container" bind:this={messagesContainer}>
      {#if messages.length === 0}
        <div class="welcome">
          <div class="welcome-icon">🎤</div>
          <h3>Voice Chat</h3>
          <p>Speak or type to chat with Claude about your workstations.</p>
        </div>
      {/if}

      {#each messages as msg, i (i)}
        <div class="message" class:user={msg.role === 'user'} class:assistant={msg.role === 'assistant'}>
          <div class="message-bubble" class:error={msg.error}>
            <p>{msg.text}</p>
            <span class="time">{formatTime(msg.timestamp)}</span>
          </div>
        </div>
      {/each}

      {#if enabled}
        <Confirmations
          bind:this={confirmations}
          onresult={(r) => {
            messages = [...messages, { role: 'assistant', text: r.text, timestamp: Date.now(), error: r.error }];
            if (!r.error && speakReplies) speakResponse(r.text);
            scrollToBottom();
          }}
        />
      {/if}

      {#if heard}
        <div class="message user">
          <div class="message-bubble heard"><p>{heard}</p></div>
        </div>
      {/if}

      {#if live}
        <div class="message assistant">
          <div class="message-bubble thinking">
            {#if live.text}
              <p>{live.text}</p>
            {:else}
              <div class="typing-dots">
                <span></span>
                <span></span>
                <span></span>
              </div>
              {#if live.status}<span class="time">{live.status}</span>{/if}
            {/if}
          </div>
        </div>
      {/if}
    </div>

    <!-- Controls Area -->
    <div class="controls-area">
      {#if showInput}
        <div class="input-container">
          <textarea
            bind:this={inputField}
            bind:value={inputText}
            placeholder="Type your message..."
            rows="2"
            onkeydown={onKeyDown}
            disabled={isBusy}
          ></textarea>
          <div class="input-actions">
            <button
              class="cancel-btn"
              onclick={() => {
                showInput = false;
                inputText = '';
              }}
              disabled={isBusy}
            >
              Cancel
            </button>
            <button class="send-btn" onclick={() => sendMessage()} disabled={isBusy || !inputText.trim()}>
              {isBusy ? 'Sending…' : 'Send'}
            </button>
          </div>
        </div>
      {:else}
        <div class="button-group">
          {#if voiceSupported}
            {#if isRecording}
              <div class="recording-indicator">
                <span class="dot"></span>
                <span>Recording…</span>
              </div>
              <button class="mic-btn active" onclick={stopDictation} aria-label="Stop recording">
                🎙️ Stop
              </button>
            {:else}
              <button
                class="mic-btn"
                onclick={startDictation}
                disabled={isBusy}
                aria-label="Start voice recording"
              >
                🎤 Dictate
              </button>
            {/if}
          {/if}
          <button
            class="type-btn"
            onclick={openTyping}
            disabled={isBusy || isRecording}
            aria-label="Type a message"
          >
            ⌨️ Type
          </button>

          {#if isSpeaking}
            <button class="stop-speak-btn" onclick={stopSpeaking} aria-label="Stop speaking">
              🔊 Stop
            </button>
          {/if}

          {#if messages.length > 0}
            <button class="new-btn" onclick={newConversation} disabled={isBusy} aria-label="Start new conversation">
              + New
            </button>
          {/if}
        </div>
      {/if}
      {#if synthesisSupported}
        <label class="speak-toggle">
          <input type="checkbox" bind:checked={speakReplies} onchange={() => speakReplies || stopSpeaking()} />
          Read replies aloud
        </label>
        {#if speakReplies && voices.length > 0}
          <label class="voice-pick">
            Voice
            <select value={voiceName} onchange={(e) => pickVoice((e.currentTarget as HTMLSelectElement).value)}>
              <option value="">Best available ({voices[0].label})</option>
              {#each voices as v (v.name)}
                <option value={v.name}>{v.label}</option>
              {/each}
            </select>
          </label>
          {#if bestQuality === 'standard' && isApple()}
            <p class="voice-tip">
              For a much more natural voice, download one: iPhone Settings → Accessibility → Spoken Content → Voices →
              English, then pick a voice marked Premium (Ava or Zoe sound best). It shows up here with a ★.
            </p>
          {/if}
        {/if}
      {/if}
    </div>

    {#if notice}
      <div class="notice">
        <p class="notice-text">{notice}</p>
      </div>
    {:else if !voiceSupported}
      <div class="notice">
        <p class="notice-text">Voice input isn’t supported in this browser. Tap Type and use the mic on the keyboard.</p>
      </div>
    {/if}
  </div>
{/if}

<style>
  .container {
    display: flex;
    flex-direction: column;
    height: 100%;
    background: var(--bg);
    border-radius: var(--r-md);
    overflow: hidden;
    margin-bottom: 16px;
    border: 1px solid var(--border);
  }

  .messages-container {
    flex: 1;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding: 12px;
    min-height: 180px;
  }

  .welcome {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: 12px;
    color: var(--muted);
    text-align: center;
    padding: 24px;
    flex: 1;
  }

  .welcome-icon {
    font-size: 48px;
  }

  .welcome h3 {
    margin: 0;
    font-size: 18px;
    color: var(--text);
  }

  .welcome p {
    margin: 0;
    font-size: 14px;
  }

  .message {
    display: flex;
    margin-bottom: 4px;
    animation: slideIn 0.3s ease-out;
  }

  .message.user {
    justify-content: flex-end;
  }

  .message.assistant {
    justify-content: flex-start;
  }

  @keyframes slideIn {
    from {
      opacity: 0;
      transform: translateY(8px);
    }
    to {
      opacity: 1;
      transform: translateY(0);
    }
  }

  .message-bubble {
    max-width: 80%;
    padding: 10px 12px;
    border-radius: var(--r-md);
    word-wrap: break-word;
    line-height: 1.4;
  }

  .message.user .message-bubble {
    background: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
    border-bottom-right-radius: 4px;
  }

  .message.assistant .message-bubble {
    background: var(--surface);
    border: 1px solid var(--border);
    border-bottom-left-radius: 4px;
  }

  .message-bubble p {
    margin: 0 0 4px;
    white-space: pre-wrap;
    word-break: break-word;
  }

  .time {
    font-size: 11px;
    opacity: 0.6;
  }

  .thinking {
    padding: 8px 10px;
  }

  .message-bubble.heard {
    opacity: 0.7;
    font-style: italic;
  }

  .message.assistant .message-bubble.error {
    border-color: var(--bad);
  }

  .voice-pick {
    display: flex;
    align-items: center;
    gap: 8px;
    margin-top: 8px;
    font-size: 13px;
    color: var(--muted);
  }
  .voice-pick select {
    flex: 1;
    min-width: 0;
    font: inherit;
    font-size: 16px; /* iOS zooms in on smaller fields */
    color: var(--text);
    background: var(--bg);
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    padding: 6px 8px;
  }
  .voice-tip {
    margin: 6px 0 0;
    font-size: 12px;
    color: var(--muted);
  }
  .speak-toggle {
    display: flex;
    align-items: center;
    gap: 6px;
    margin-top: 8px;
    font-size: 13px;
    color: var(--muted);
  }

  .typing-dots {
    display: flex;
    gap: 3px;
    align-items: center;
  }

  .typing-dots span {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--muted);
    animation: bounce 1.4s infinite;
  }

  .typing-dots span:nth-child(2) {
    animation-delay: 0.2s;
  }

  .typing-dots span:nth-child(3) {
    animation-delay: 0.4s;
  }

  @keyframes bounce {
    0%,
    80%,
    100% {
      opacity: 0.5;
      transform: translateY(0);
    }
    40% {
      opacity: 1;
      transform: translateY(-6px);
    }
  }

  .controls-area {
    padding: 12px;
    border-top: 1px solid var(--border);
    background: var(--surface);
  }

  .button-group {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
  }

  .recording-indicator {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 8px 12px;
    background: var(--bad);
    color: white;
    border-radius: 999px;
    font-size: 13px;
    font-weight: 600;
    flex: 1;
    min-width: 150px;
  }

  .recording-indicator .dot {
    width: 8px;
    height: 8px;
    border-radius: 50%;
    background: white;
    animation: pulse 1s infinite;
  }

  @keyframes pulse {
    0%,
    100% {
      opacity: 1;
    }
    50% {
      opacity: 0.5;
    }
  }

  button {
    font: inherit;
    font-size: 14px;
    padding: 8px 12px;
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    background: var(--surface-active);
    color: var(--text);
    cursor: pointer;
    transition: all 0.2s;
  }

  button:hover:not(:disabled) {
    background: var(--surface);
    border-color: var(--accent);
  }

  button:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .mic-btn {
    flex: 1;
    min-width: 100px;
    font-weight: 600;
  }

  .mic-btn.active {
    background: var(--bad);
    color: white;
    border-color: var(--bad);
  }

  .type-btn {
    flex: 1;
    min-width: 100px;
    font-weight: 600;
  }

  .stop-speak-btn {
    flex: 1;
    min-width: 100px;
    background: var(--accent-soft);
    border-color: var(--accent);
    color: var(--accent);
    font-weight: 600;
  }

  .new-btn {
    min-width: 80px;
    font-weight: 600;
  }

  .input-container {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  textarea {
    font: inherit;
    font-size: 14px;
    padding: 8px 10px;
    border: 1px solid var(--border);
    border-radius: var(--r-sm);
    background: var(--bg);
    color: var(--text);
    resize: vertical;
    min-height: 50px;
    max-height: 100px;
  }

  textarea:focus {
    outline: none;
    border-color: var(--accent);
  }

  textarea:disabled {
    opacity: 0.6;
  }

  .input-actions {
    display: flex;
    gap: 8px;
  }

  .cancel-btn,
  .send-btn {
    flex: 1;
  }

  .send-btn {
    background: var(--accent);
    color: #0b1220;
    box-shadow: var(--glow);
    border-color: var(--accent);
    font-weight: 600;
  }

  .send-btn:disabled {
    opacity: 0.6;
  }

  .notice {
    padding: 8px 12px;
    background: color-mix(in srgb, var(--muted) 10%, transparent);
    border-top: 1px solid var(--border);
  }

  .notice-text {
    margin: 0;
    font-size: 12px;
    color: var(--muted);
  }

  .muted {
    color: var(--muted);
    text-align: center;
    padding: 20px;
  }

  /* Mobile optimization */
  @media (max-width: 480px) {
    .message-bubble {
      max-width: 90%;
    }

    button {
      font-size: 13px;
      padding: 7px 10px;
    }

    .mic-btn,
    .type-btn,
    .stop-speak-btn,
    .new-btn {
      min-width: auto;
    }

    .recording-indicator {
      flex: 1;
    }
  }
</style>
