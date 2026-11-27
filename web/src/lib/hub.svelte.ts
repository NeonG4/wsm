// Live connection to the hub's /ws/phone socket, exposed as reactive state.

import {
  CLOSE_UNAUTHORIZED,
  type HubToPhone,
  type PairResponse,
  type PhoneMeshInfo,
  type PhoneToHub,
  type Stats,
  type WorkstationView,
} from './protocol';
import { loadSettings, normalizeHubUrl, saveSettings, type Settings } from './settings';
import { mesh } from './mesh.svelte';
import { meshRoute, RouteError, type MeshRoute } from './meshRoutes';

export type HubStatus = 'unpaired' | 'connecting' | 'online' | 'offline';

/** Why the hub is unreachable, according to the watchdog (reachable without Tailscale). */
export type Diagnosis =
  | { kind: 'unknown' }
  | { kind: 'phone-cant-reach' }
  | { kind: 'hub-down'; lastSeenMs: number | null };

const HISTORY_LEN = 60;
const MAX_RETRY_MS = 15_000;
/** Opening the app (or returning to it) takes a moment to connect; don't cry "offline" before then. */
const GRACE_MS = 3000;

function sortWorkstations(list: WorkstationView[]) {
  list.sort(
    (a, b) =>
      Number(b.info.is_primary) - Number(a.info.is_primary) ||
      a.info.name.localeCompare(b.info.name, undefined, { sensitivity: 'base' }),
  );
}

export class PairError extends Error {}

/** A hub API call failed. `status` is 0 when the hub couldn't be reached at all. */
export class ApiError extends Error {
  constructor(
    public status: number,
    message: string,
  ) {
    super(message);
  }
}

class Hub {
  settings = $state<Settings>(loadSettings());
  status = $state<HubStatus>('connecting');
  /** Why the phone is unpaired, if the hub kicked it out. */
  notice = $state<string | null>(null);
  workstations = $state<WorkstationView[]>([]);
  /** Recent CPU % samples per workstation, for sparklines. */
  cpuHistory = $state<Record<string, number[]>>({});
  /** Ticks every second so "last seen" labels stay current. */
  now = $state(Date.now());
  diagnosis = $state<Diagnosis>({ kind: 'unknown' });
  /** When the current not-connected stretch began (app start, resume, or a dropped link). */
  #troubleSince = $state(Date.now());

  #socket: WebSocket | null = null;
  #retryMs = 1000;
  #retryTimer: ReturnType<typeof setTimeout> | undefined;
  #started = false;

  get paired() {
    return !!this.settings.token;
  }

  /** Still inside the grace window after opening/resuming or a dropped connection. */
  get settling() {
    return this.status !== 'online' && this.now - this.#troubleSince < GRACE_MS;
  }

  /** The hub is unreachable, but the phone talks to workstations directly (the mesh). */
  get viaMesh() {
    return this.status !== 'online' && mesh.available;
  }

  /** Connected (to the hub or the mesh), or close enough that the UI should keep showing the last known state. */
  get looksOnline() {
    return this.status === 'online' || this.settling || this.viaMesh;
  }

  /** A connection problem worth telling the user about. */
  get problem() {
    return (this.status === 'connecting' || this.status === 'offline') && !this.settling;
  }

  #setStatus(next: HubStatus) {
    if (this.status === 'online' && next !== 'online') {
      this.#troubleSince = Date.now();
      this.now = Date.now();
    }
    this.status = next;
  }

  start() {
    if (this.#started) return;
    this.#started = true;
    setInterval(() => (this.now = Date.now()), 1000);
    // iOS suspends sockets in the background; reconnect as soon as the app is visible again.
    document.addEventListener('visibilitychange', () => {
      if (document.visibilityState !== 'visible' || this.status === 'online') return;
      // Back from the background: give the connection a fresh grace window.
      this.#troubleSince = Date.now();
      this.now = Date.now();
      this.reconnectNow();
    });
    window.addEventListener('online', () => this.status === 'offline' && this.reconnectNow());
    mesh.hooks = {
      view: (w) => this.#meshView(w),
      stats: (id, stats) => this.#meshStats(id, stats),
      members: () => this.#meshPresence(),
    };
    if (this.paired) mesh.start();
    this.#connect();
  }

  get(id: string): WorkstationView | undefined {
    return this.workstations.find((w) => w.info.id === id);
  }

  reconnectNow() {
    clearTimeout(this.#retryTimer);
    this.#retryMs = 1000;
    if (this.#socket && this.#socket.readyState <= WebSocket.OPEN) return;
    this.#connect();
  }

  apiUrl(path: string, hubUrl = this.settings.hubUrl) {
    return `${hubUrl}${path}`;
  }

  /** Set by the Face ID module: asks the user to confirm with Face ID; resolves true if they did. */
  onFaceIdNeeded: (() => Promise<boolean>) | null = null;

  /** The hub wants a fresh Face ID check (HTTP 428): do it, then the caller retries once. */
  async #faceIdThenRetry(status: number, retried: boolean) {
    const ok = status === 428 && !retried && this.onFaceIdNeeded ? await this.onFaceIdNeeded() : false;
    // Workstations check Face ID from the mesh ticket: get one that knows about this check.
    if (ok) await this.#learnMesh();
    return ok;
  }

  /** The request through the mesh: straight to the workstation, or via another one. */
  async #meshApi<T>(route: MeshRoute, path: string, init: RequestInit, retried: boolean): Promise<T> {
    const reply = await mesh.request(route.dst, route.request, route.timeoutMs);
    if (reply.type === 'agent') {
      try {
        return route.out(reply.answer) as T;
      } catch (e) {
        if (e instanceof RouteError) throw new ApiError(e.status, e.message);
        throw e;
      }
    }
    if (reply.type === 'error') {
      if (reply.code === 'face_id') {
        if (await this.#faceIdThenRetry(428, retried)) return this.api<T>(path, init, true);
        throw new ApiError(428, 'This needs a Face ID check, which goes through the hub, and the hub is unreachable.');
      }
      const status = { offline: 503, timeout: 504, refused: 403, bad_request: 400 }[reply.code] ?? 502;
      throw new ApiError(status, reply.message);
    }
    throw new ApiError(502, 'Unexpected answer from the workstation.');
  }

  /** Authenticated call to the hub's REST API. Throws `ApiError` with a user-facing message. */
  async api<T>(path: string, init: RequestInit = {}, retried = false): Promise<T> {
    const token = this.settings.token;
    if (!token) throw new ApiError(401, 'This phone isn’t paired.');
    // Hub down: workstation requests go through the mesh instead.
    const route = meshRoute(path, init);
    if (route && this.status !== 'online' && mesh.canReach(route.dst)) return this.#meshApi<T>(route, path, init, retried);
    let res: Response;
    try {
      res = await fetch(this.apiUrl(path), {
        ...init,
        headers: { ...init.headers, Authorization: `Bearer ${token}` },
      });
    } catch {
      if (route && mesh.canReach(route.dst)) return this.#meshApi<T>(route, path, init, retried);
      throw new ApiError(0, 'Can’t reach the hub.');
    }
    if (res.status === 401) {
      this.forget('This phone is no longer paired with the hub. Pair it again to continue.');
      throw new ApiError(401, 'This phone is no longer paired.');
    }
    if (await this.#faceIdThenRetry(res.status, retried)) return this.api<T>(path, init, true);
    if (res.status === 204) return undefined as T;
    const body = await res.json().catch(() => ({}));
    if (!res.ok) throw new ApiError(res.status, body.error ?? `The hub returned HTTP ${res.status}.`);
    return body as T;
  }

  /**
   * Authenticated call whose answer arrives as JSON lines (Claude's live view): `onLine` gets
   * each one as it comes. Throws `ApiError` like `api`.
   */
  async stream(path: string, init: RequestInit, onLine: (line: unknown) => void, retried = false): Promise<void> {
    const token = this.settings.token;
    if (!token) throw new ApiError(401, 'This phone isn’t paired.');
    let res: Response;
    try {
      res = await fetch(this.apiUrl(path), { ...init, headers: { ...init.headers, Authorization: `Bearer ${token}` } });
    } catch {
      throw new ApiError(0, 'Can’t reach the hub.');
    }
    if (res.status === 401) {
      this.forget('This phone is no longer paired with the hub. Pair it again to continue.');
      throw new ApiError(401, 'This phone is no longer paired.');
    }
    if (await this.#faceIdThenRetry(res.status, retried)) return this.stream(path, init, onLine, true);
    if (!res.ok || !res.body) {
      const body = await res.json().catch(() => ({}));
      throw new ApiError(res.status, body.error ?? `The hub returned HTTP ${res.status}.`);
    }
    const reader = res.body.pipeThrough(new TextDecoderStream()).getReader();
    let buffer = '';
    const take = (line: string) => {
      if (!line.trim()) return;
      try {
        onLine(JSON.parse(line));
      } catch {
        // A broken line: skip it rather than lose the rest.
      }
    };
    try {
      for (;;) {
        const { value, done } = await reader.read();
        if (done) break;
        buffer += value;
        let nl: number;
        while ((nl = buffer.indexOf('\n')) >= 0) {
          take(buffer.slice(0, nl));
          buffer = buffer.slice(nl + 1);
        }
      }
    } catch {
      throw new ApiError(0, 'Lost the connection to the hub.');
    }
    take(buffer);
  }

  /** WebSocket base URL of the hub, e.g. wss://desk.tail1234.ts.net */
  wsBase() {
    const base = this.settings.hubUrl || `${location.protocol}//${location.host}`;
    return base.replace(/^http/, 'ws');
  }

  /** Authenticated binary download (images). Returns the blob and response headers. */
  async blob(path: string, retried = false): Promise<{ blob: Blob; headers: Headers }> {
    const token = this.settings.token;
    if (!token) throw new ApiError(401, 'This phone isn’t paired.');
    let res: Response;
    try {
      res = await fetch(this.apiUrl(path), { headers: { Authorization: `Bearer ${token}` }, cache: 'no-store' });
    } catch {
      throw new ApiError(0, 'Can’t reach the hub.');
    }
    if (res.status === 401) {
      this.forget('This phone is no longer paired with the hub. Pair it again to continue.');
      throw new ApiError(401, 'This phone is no longer paired.');
    }
    if (await this.#faceIdThenRetry(res.status, retried)) return this.blob(path, true);
    if (!res.ok) {
      const body = await res.json().catch(() => ({}));
      throw new ApiError(res.status, body.error ?? `The hub returned HTTP ${res.status}.`);
    }
    return { blob: await res.blob(), headers: res.headers };
  }

  #wsUrl() {
    return `${this.wsBase()}/ws/phone`;
  }

  /** Redeem a pairing code. Throws `PairError` with a message meant for the user. */
  async pair(hubInput: string, code: string, deviceName: string) {
    const hubUrl = normalizeHubUrl(hubInput);
    let res: Response;
    try {
      res = await fetch(this.apiUrl('/api/pair', hubUrl), {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ code, device_name: deviceName }),
      });
    } catch {
      throw new PairError(
        `Couldn't reach the hub${hubUrl ? ` at ${hubUrl}` : ''}. Check that Tailscale is on (on this phone), that wsm is running on the primary workstation, and that the hub is published there with \`tailscale serve --bg 7420\`.`,
      );
    }
    if (res.status === 401) {
      throw new PairError('That code is wrong or has expired. Run `wsm pair` again for a fresh one.');
    }
    if (!res.ok) throw new PairError(`The hub returned an error (HTTP ${res.status}).`);

    const { token, device } = (await res.json()) as PairResponse;
    this.settings = { hubUrl, token, deviceId: device.id, deviceName: device.name };
    saveSettings(this.settings);
    this.notice = null;
    this.workstations = [];
    this.cpuHistory = {};
    this.#socket?.close();
    this.#connect();
  }

  /**
   * The hub moved to another computer (`wsm hub import`): check this phone's pairing works at
   * the new address, then switch to it. Throws `PairError` with a message for the user.
   */
  async moveHub(input: string) {
    const hubUrl = normalizeHubUrl(input);
    const token = this.settings.token;
    if (!hubUrl || !token) throw new PairError('Type the hub’s new https:// address.');
    let res: Response;
    try {
      res = await fetch(this.apiUrl('/api/me', hubUrl), { headers: { Authorization: `Bearer ${token}` } });
    } catch {
      throw new PairError(`Couldn’t reach ${hubUrl}. Is Tailscale on, and is it published there with \`tailscale serve --bg 7420\`?`);
    }
    if (res.status === 401) throw new PairError('That hub doesn’t know this phone. Was the hub imported there (`wsm hub import`)?');
    if (!res.ok) throw new PairError(`That hub answered HTTP ${res.status}.`);
    this.settings = { ...this.settings, hubUrl };
    saveSettings(this.settings);
    this.workstations = [];
    this.cpuHistory = {};
    const old = this.#socket;
    this.#socket = null;
    old?.close();
    this.#connect();
  }

  /** Remove this phone from the hub (best effort) and forget the token. */
  async unpair() {
    const { token } = this.settings;
    if (token) {
      try {
        await fetch(this.apiUrl('/api/me'), {
          method: 'DELETE',
          headers: { Authorization: `Bearer ${token}` },
        });
      } catch {
        // Hub unreachable: forget locally anyway. It can be revoked later with `wsm revoke`.
      }
    }
    this.forget(null);
  }

  /** Forget this phone's pairing (the hub said the token is no longer valid). */
  forget(notice: string | null) {
    mesh.forget();
    this.settings = { ...this.settings, token: null, deviceId: null, deviceName: null };
    saveSettings(this.settings);
    this.notice = notice;
    this.workstations = [];
    this.cpuHistory = {};
    clearTimeout(this.#retryTimer);
    const socket = this.#socket;
    this.#socket = null;
    socket?.close();
    this.status = 'unpaired';
  }

  #connect() {
    const token = this.settings.token;
    if (!token) {
      this.status = 'unpaired';
      return;
    }
    this.#setStatus('connecting');
    let socket: WebSocket;
    try {
      socket = new WebSocket(this.#wsUrl());
    } catch {
      this.#setStatus('offline');
      return;
    }
    this.#socket = socket;

    socket.onopen = () => {
      const auth: PhoneToHub = { type: 'auth', token };
      socket.send(JSON.stringify(auth));
    };
    socket.onmessage = (e) => {
      // The first message after a successful auth is the snapshot.
      if (this.status !== 'online') {
        this.status = 'online';
        this.#retryMs = 1000;
        this.diagnosis = { kind: 'unknown' };
        this.#learnWatchdog();
        this.#learnMesh();
      }
      this.#handle(JSON.parse(e.data) as HubToPhone);
    };
    socket.onclose = (e) => {
      if (this.#socket !== socket) return;
      if (e.code === CLOSE_UNAUTHORIZED) {
        this.forget('This phone is no longer paired with the hub. Pair it again to continue.');
        return;
      }
      this.#setStatus('offline');
      this.#meshPresence();
      this.#diagnose();
      this.#retryTimer = setTimeout(() => this.#connect(), this.#retryMs);
      this.#retryMs = Math.min(this.#retryMs * 2, MAX_RETRY_MS);
    };
  }

  /** Remember where the watchdog is, so we can ask it when the hub is unreachable. */
  async #learnWatchdog() {
    try {
      const { url } = await this.api<{ url: string | null }>('/api/watchdog');
      if (url !== (this.settings.watchdogUrl ?? null)) {
        this.settings = { ...this.settings, watchdogUrl: url };
        saveSettings(this.settings);
      }
    } catch {
      // Older hub or transient error; keep what we had.
    }
  }

  /** A ticket and the workstations' addresses, so the phone can reach them without the hub. */
  async #learnMesh() {
    try {
      mesh.setInfo(await this.api<PhoneMeshInfo>('/api/mesh'));
      mesh.start();
    } catch {
      // Older hub without the mesh: keep whatever we had.
    }
  }

  // While the hub is unreachable, the mesh keeps the list current.
  #meshView(w: WorkstationView) {
    if (this.status === 'online') return;
    const i = this.workstations.findIndex((x) => x.info.id === w.info.id);
    if (i >= 0) this.workstations[i] = { ...w, pending_power: this.workstations[i].pending_power };
    else {
      this.workstations.push(w);
      sortWorkstations(this.workstations);
    }
    if (w.stats) this.#pushCpu(w.info.id, w.stats.cpu_percent);
  }

  #meshStats(id: string, stats: Stats) {
    if (this.status === 'online') return;
    const w = this.get(id);
    if (w) {
      w.stats = stats;
      w.last_seen_ms = stats.timestamp_ms;
      w.presence = 'online';
    }
    this.#pushCpu(id, stats.cpu_percent);
  }

  #meshPresence() {
    if (this.status === 'online' || !mesh.available) return;
    for (const w of this.workstations) {
      const reachable = mesh.canReach(w.info.id);
      if (reachable && w.presence !== 'online') w.presence = 'online';
      else if (!reachable && w.presence === 'online') w.presence = 'lost';
    }
  }

  /** Ask the watchdog whether the hub is still checking in (works without Tailscale). */
  async #diagnose() {
    const url = this.settings.watchdogUrl;
    if (!url) return;
    try {
      const res = await fetch(`${url}/status`, { cache: 'no-store' });
      const s = (await res.json()) as { last_heartbeat_ms: number | null; down: boolean | null };
      if (this.status === 'online') return;
      this.diagnosis =
        s.down === false ? { kind: 'phone-cant-reach' } : { kind: 'hub-down', lastSeenMs: s.last_heartbeat_ms };
    } catch {
      // No internet at all, so nothing to learn.
      this.diagnosis = { kind: 'unknown' };
    }
  }

  #handle(msg: HubToPhone) {
    switch (msg.type) {
      case 'snapshot':
        this.workstations = msg.workstations;
        for (const w of msg.workstations) if (w.stats) this.#pushCpu(w.info.id, w.stats.cpu_percent);
        break;
      case 'workstation': {
        const i = this.workstations.findIndex((w) => w.info.id === msg.workstation.info.id);
        if (i >= 0) this.workstations[i] = msg.workstation;
        else {
          this.workstations.push(msg.workstation);
          sortWorkstations(this.workstations);
        }
        break;
      }
      case 'stats': {
        const w = this.get(msg.id);
        if (w) {
          w.stats = msg.stats;
          w.last_seen_ms = msg.stats.timestamp_ms;
        }
        this.#pushCpu(msg.id, msg.stats.cpu_percent);
        break;
      }
      case 'removed':
        this.workstations = this.workstations.filter((w) => w.info.id !== msg.id);
        break;
    }
  }

  #pushCpu(id: string, value: number) {
    // Read back through the reactive proxy: `??=` would hand us the raw, untracked array.
    this.cpuHistory[id] ??= [];
    const h = this.cpuHistory[id];
    h.push(value);
    if (h.length > HISTORY_LEN) h.splice(0, h.length - HISTORY_LEN);
  }
}

export const hub = new Hub();
