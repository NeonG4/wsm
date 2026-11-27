import { faceIdPrompt } from './faceid.svelte';
import { hub } from './hub.svelte';
import { CLOSE_UNAUTHORIZED, type InputEvent, type InputServer } from './protocol';

/** Events are sent in small batches this often, so pointer moves don't flood the hub. */
const FLUSH_MS = 24;
const MAX_BATCH = 64;

/**
 * A phone's remote mouse and keyboard for one workstation (`/ws/input/{id}`).
 * Connects on first use and reconnects on the next event after a drop.
 */
export class RemoteInput {
  state = $state<'off' | 'connecting' | 'ready'>('off');
  /** Why it isn't working, if the hub or workstation refused. */
  error = $state<string | null>(null);

  #id: string;
  #socket: WebSocket | null = null;
  #queue: InputEvent[] = [];
  #timer: ReturnType<typeof setTimeout> | null = null;

  constructor(workstationId: string) {
    this.#id = workstationId;
  }

  open() {
    if (this.#socket) return;
    this.state = 'connecting';
    const s = new WebSocket(`${hub.wsBase()}/ws/input/${encodeURIComponent(this.#id)}`);
    this.#socket = s;
    s.onopen = () => s.send(JSON.stringify({ type: 'start', token: hub.settings.token ?? '' }));
    s.onmessage = (e) => {
      if (typeof e.data !== 'string') return;
      let m: InputServer;
      try {
        m = JSON.parse(e.data);
      } catch {
        return;
      }
      if (m.type === 'ready') {
        this.state = 'ready';
        this.error = null;
        this.#flush();
      } else if (m.message === 'FACE_ID_NEEDED') {
        this.#drop(s);
        faceIdPrompt.request().then((ok) => {
          if (ok) this.open();
          else this.error = 'Face ID is needed to use the mouse and keyboard.';
        });
      } else {
        this.error = m.message;
      }
    };
    s.onclose = (e) => {
      if (this.#socket !== s) return;
      this.#drop(s);
      if (e.code === CLOSE_UNAUTHORIZED) {
        hub.forget('This phone is no longer paired with the hub. Pair it again to continue.');
      }
    };
  }

  close() {
    const s = this.#socket;
    if (s) {
      this.#drop(s);
      s.close();
    }
    this.error = null;
  }

  #drop(s: WebSocket) {
    if (this.#socket === s) this.#socket = null;
    this.state = 'off';
    this.#queue = [];
    if (this.#timer) clearTimeout(this.#timer);
    this.#timer = null;
  }

  /** Queue an event. Moves and scrolls that pile up between sends are merged. */
  send(event: InputEvent) {
    if (!this.#socket) this.open();
    const last = this.#queue[this.#queue.length - 1];
    if (event.type === 'move_rel' && last?.type === 'move_rel') {
      last.dx += event.dx;
      last.dy += event.dy;
    } else if (event.type === 'move_abs' && last?.type === 'move_abs') {
      last.x = event.x;
      last.y = event.y;
    } else if (event.type === 'scroll' && last?.type === 'scroll') {
      last.dx += event.dx;
      last.dy += event.dy;
    } else if (event.type === 'zoom' && last?.type === 'zoom' && Math.sign(last.steps) === Math.sign(event.steps)) {
      last.steps = Math.max(-20, Math.min(20, last.steps + event.steps));
    } else if (this.#queue.length < 512) {
      this.#queue.push({ ...event });
    }
    this.#timer ??= setTimeout(() => this.#flush(), FLUSH_MS);
  }

  #flush() {
    this.#timer = null;
    const s = this.#socket;
    if (!s || this.state !== 'ready' || !this.#queue.length) return;
    s.send(JSON.stringify({ type: 'events', events: this.#queue.splice(0, MAX_BATCH) }));
    if (this.#queue.length) this.#timer = setTimeout(() => this.#flush(), FLUSH_MS);
  }
}
