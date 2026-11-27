// The phone's side of the mesh: a socket to every workstation it knows (in parallel), each
// workstation's live state straight from it, and requests routed to any workstation through
// whichever socket is open. The hub hands out the ticket and the addresses; after that this
// works without the hub (iOS Safari can't listen, so the phone only ever dials out).

import {
  CLOSE_UNAUTHORIZED,
  type MeshMember,
  type MeshReply,
  type MeshRequest,
  type MeshToPhone,
  type PeerAddr,
  type PhoneMeshInfo,
  type PhoneToMesh,
  type Stats,
  type WorkstationView,
} from './protocol';

const KEY = 'wsm.mesh.v1';
const MAX_RETRY_MS = 30_000;
/** Workstations only reachable through another one: ask for their state this often. */
const RELAYED_VIEW_MS = 10_000;

function load(): PhoneMeshInfo | null {
  try {
    const raw = localStorage.getItem(KEY);
    return raw ? (JSON.parse(raw) as PhoneMeshInfo) : null;
  } catch {
    return null;
  }
}

function store(info: PhoneMeshInfo | null) {
  try {
    if (info) localStorage.setItem(KEY, JSON.stringify(info));
    else localStorage.removeItem(KEY);
  } catch {
    // Not persisted: the hub hands it out again next time.
  }
}

function socketUrl(endpoint: string) {
  return `${endpoint.replace(/\/+$/, '').replace(/^http/, 'ws')}/ws/mesh/phone`;
}

function randomId() {
  const b = new Uint8Array(12);
  crypto.getRandomValues(b);
  return Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('');
}

interface Link {
  endpoint: string;
  socket: WebSocket | null;
  /** The workstation at the other end, once it said hello. */
  node: string | null;
  retryMs: number;
  timer: ReturnType<typeof setTimeout> | undefined;
  members: MeshMember[];
}

interface Waiting {
  resolve: (r: MeshReply) => void;
  link: Link;
}

export interface MeshHooks {
  /** A workstation's own state arrived (directly or relayed). */
  view(w: WorkstationView): void;
  stats(id: string, stats: Stats): void;
  /** Who's reachable changed. */
  members(): void;
}

class Mesh {
  info = $state<PhoneMeshInfo | null>(load());
  /** Workstations this phone has an open socket to. */
  direct = $state<string[]>([]);
  /** Everyone any open socket knows of; online if any of them can reach it. */
  members = $state<Record<string, MeshMember>>({});
  hooks: MeshHooks | null = null;

  #links = new Map<string, Link>();
  #waiting = new Map<number, Waiting>();
  #nextId = 1;
  #started = false;

  get available() {
    return this.direct.length > 0;
  }

  /** Can a request reach this workstation right now? */
  canReach(id: string) {
    return this.direct.includes(id) || (this.available && !!this.members[id]?.online);
  }

  start() {
    if (this.#started) return;
    this.#started = true;
    document.addEventListener('visibilitychange', () => {
      if (document.visibilityState === 'visible') this.reconnectNow();
    });
    setInterval(() => this.#pollRelayed(), RELAYED_VIEW_MS);
    this.#connectAll();
  }

  /** Fresh ticket and addresses from the hub. */
  setInfo(info: PhoneMeshInfo) {
    const old = this.info;
    this.info = info;
    store(info);
    // A fresher ticket (e.g. after Face ID) goes to the sockets already open.
    if (old && old.ticket.sig !== info.ticket.sig) {
      for (const l of this.#links.values()) this.#send(l, { type: 'ticket', ticket: info.ticket });
    }
    this.#connectAll();
  }

  /** Unpaired: close everything and forget the ticket. */
  forget() {
    this.info = null;
    store(null);
    for (const l of this.#links.values()) {
      clearTimeout(l.timer);
      l.socket?.close();
    }
    this.#links.clear();
    this.direct = [];
    this.members = {};
  }

  reconnectNow() {
    for (const l of this.#links.values()) {
      if (!l.socket || l.socket.readyState > WebSocket.OPEN) {
        clearTimeout(l.timer);
        l.retryMs = 1000;
        this.#open(l);
      }
    }
  }

  #connectAll() {
    if (!this.info) return;
    for (const m of this.info.members) {
      if (!this.#links.has(m.endpoint)) {
        const link: Link = { endpoint: m.endpoint, socket: null, node: null, retryMs: 1000, timer: undefined, members: [] };
        this.#links.set(m.endpoint, link);
        this.#open(link);
      }
    }
  }

  /** Learned of a member from a workstation (works without the hub). */
  #learn(members: MeshMember[]) {
    if (!this.info) return;
    let grew = false;
    for (const m of members) {
      if (m.endpoint && !this.info.members.some((x) => x.endpoint === m.endpoint)) {
        this.info.members.push({ id: m.id, name: m.name, endpoint: m.endpoint } satisfies PeerAddr);
        grew = true;
      }
    }
    if (grew) {
      store($state.snapshot(this.info) as PhoneMeshInfo);
      this.#connectAll();
    }
  }

  #open(link: Link) {
    const info = this.info;
    if (!info) return;
    let socket: WebSocket;
    try {
      socket = new WebSocket(socketUrl(link.endpoint));
    } catch {
      return this.#retry(link);
    }
    link.socket = socket;
    socket.onopen = () => this.#send(link, { type: 'auth', ticket: info.ticket });
    socket.onmessage = (e) => {
      if (link.socket !== socket) return;
      let msg: MeshToPhone;
      try {
        msg = JSON.parse(e.data) as MeshToPhone;
      } catch {
        return;
      }
      this.#handle(link, msg);
    };
    socket.onclose = (e) => {
      if (link.socket !== socket) return;
      link.socket = null;
      this.#down(link);
      if (e.code === CLOSE_UNAUTHORIZED) {
        // The ticket is void (unpaired, or expired with the hub down). Wait for a new one.
        link.retryMs = MAX_RETRY_MS;
      }
      this.#retry(link);
    };
  }

  #retry(link: Link) {
    clearTimeout(link.timer);
    link.timer = setTimeout(() => this.#open(link), link.retryMs * (1 + Math.random() * 0.2));
    link.retryMs = Math.min(link.retryMs * 2, MAX_RETRY_MS);
  }

  #down(link: Link) {
    if (link.node) this.direct = this.direct.filter((d) => d !== link.node);
    link.node = null;
    link.members = [];
    this.#mergeMembers();
    // Requests in flight on this socket: retry them elsewhere.
    for (const [id, w] of this.#waiting) {
      if (w.link === link) {
        this.#waiting.delete(id);
        w.resolve({ type: 'error', code: 'timeout', message: 'the connection dropped' });
      }
    }
  }

  #send(link: Link, msg: PhoneToMesh) {
    if (link.socket?.readyState === WebSocket.OPEN) link.socket.send(JSON.stringify(msg));
  }

  #handle(link: Link, msg: MeshToPhone) {
    switch (msg.type) {
      case 'welcome':
        link.node = msg.node;
        link.retryMs = 1000;
        if (!this.direct.includes(msg.node)) this.direct = [...this.direct, msg.node];
        link.members = msg.members;
        this.#learn(msg.members);
        this.#mergeMembers();
        break;
      case 'members':
        link.members = msg.members;
        this.#learn(msg.members);
        this.#mergeMembers();
        break;
      case 'workstation':
        this.hooks?.view(msg.workstation);
        break;
      case 'stats':
        this.hooks?.stats(msg.id, msg.stats);
        break;
      case 'reply': {
        const w = this.#waiting.get(msg.id);
        if (w) {
          this.#waiting.delete(msg.id);
          w.resolve(msg.reply);
        }
        break;
      }
    }
  }

  #mergeMembers() {
    const merged: Record<string, MeshMember> = {};
    for (const l of this.#links.values()) {
      if (!l.node) continue;
      for (const m of l.members) {
        const prev = merged[m.id];
        merged[m.id] = prev
          ? { ...prev, online: prev.online || m.online, endpoint: prev.endpoint ?? m.endpoint }
          : { ...m };
      }
    }
    for (const d of this.direct) if (merged[d]) merged[d].online = true;
    this.members = merged;
    this.hooks?.members();
  }

  /** Open sockets, best first for `dst`: its own, then the rest. */
  #routes(dst: string): Link[] {
    const open = [...this.#links.values()].filter((l) => l.node && l.socket?.readyState === WebSocket.OPEN);
    return open.sort((a, b) => Number(b.node === dst) - Number(a.node === dst));
  }

  /**
   * Ask a workstation through the mesh. If the socket used drops or doesn't answer, it tries
   * once more through another one with the same message id, so the workstation runs it once.
   */
  async request(dst: string, request: MeshRequest, timeoutMs: number): Promise<MeshReply> {
    const msgId = randomId();
    const routes = this.#routes(dst).slice(0, 2);
    if (!routes.length) return { type: 'error', code: 'offline', message: 'No workstation is reachable directly.' };
    let last: MeshReply = { type: 'error', code: 'timeout', message: 'No answer.' };
    for (const link of routes) {
      const id = this.#nextId++;
      last = await new Promise<MeshReply>((resolve) => {
        const timer = setTimeout(() => {
          this.#waiting.delete(id);
          resolve({ type: 'error', code: 'timeout', message: 'The workstation didn’t answer in time.' });
        }, timeoutMs);
        this.#waiting.set(id, {
          link,
          resolve: (r) => {
            clearTimeout(timer);
            resolve(r);
          },
        });
        this.#send(link, { type: 'request', id, dst, msg_id: msgId, request });
      });
      if (!(last.type === 'error' && last.code === 'timeout')) return last;
    }
    return last;
  }

  /** Keep the state of workstations we only reach through another one fresh. */
  async #pollRelayed() {
    if (!this.available || document.visibilityState !== 'visible' || !this.hooks) return;
    const relayed = Object.values(this.members).filter((m) => m.online && !this.direct.includes(m.id));
    for (const m of relayed) {
      const r = await this.request(m.id, { type: 'view' }, 5000);
      if (r.type === 'view') this.hooks.view(r.workstation);
    }
  }

  /** For Settings: which workstations are linked, and how. */
  summary() {
    return Object.values(this.members)
      .map((m) => ({ ...m, direct: this.direct.includes(m.id) }))
      .sort((a, b) => a.name.localeCompare(b.name));
  }
}

export const mesh = new Mesh();
