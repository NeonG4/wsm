// Watchdog for the Workstation Manager hub.
//
// The hub POSTs /heartbeat every minute (authenticated with HEARTBEAT_SECRET) and includes
// the phones' push endpoints and the VAPID keys. A cron trigger runs every minute: if the
// hub has been quiet for DOWN_AFTER_MS, every phone gets one "hub unreachable" push (a push
// with no payload, which the app's service worker turns into that notification). When the
// hub checks in again, the reply tells it so it can announce it's back.
//
// GET /status lets the phone app tell "hub down" apart from "my phone can't reach it"
// (e.g. Tailscale switched off). It reveals only the time of the last heartbeat.

import { pushEmpty, type Vapid } from './vapid';

export interface Env {
  DB: D1Database;
  HEARTBEAT_SECRET: string;
}

const DOWN_AFTER_MS = 3 * 60_000;
const MAX_ENDPOINTS = 50;

interface HubRow {
  last_ms: number;
  hub_name: string;
  endpoints: string;
  vapid: string;
  down_notified: number;
}

interface Heartbeat {
  hub_name?: string;
  endpoints?: unknown;
  vapid?: Partial<Vapid>;
}

const CORS = {
  'Access-Control-Allow-Origin': '*',
  'Access-Control-Allow-Methods': 'GET, OPTIONS',
  'Access-Control-Allow-Headers': 'Content-Type',
};

function json(body: unknown, status = 200, extra: Record<string, string> = {}) {
  return new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json', ...extra } });
}

/** Compare secrets without leaking how much matched through timing. */
async function sameSecret(a: string, b: string) {
  const enc = new TextEncoder();
  const [ha, hb] = await Promise.all([
    crypto.subtle.digest('SHA-256', enc.encode(a)),
    crypto.subtle.digest('SHA-256', enc.encode(b)),
  ]);
  const x = new Uint8Array(ha);
  const y = new Uint8Array(hb);
  let diff = 0;
  for (let i = 0; i < x.length; i++) diff |= x[i] ^ y[i];
  return diff === 0;
}

async function loadHub(env: Env) {
  return env.DB.prepare('SELECT last_ms, hub_name, endpoints, vapid, down_notified FROM hub WHERE id = 1').first<HubRow>();
}

async function heartbeat(request: Request, env: Env) {
  const auth = request.headers.get('Authorization') ?? '';
  if (!env.HEARTBEAT_SECRET || !(await sameSecret(auth, `Bearer ${env.HEARTBEAT_SECRET}`))) {
    return json({ error: 'unauthorized' }, 401);
  }
  let body: Heartbeat;
  try {
    body = await request.json();
  } catch {
    return json({ error: 'expected JSON' }, 400);
  }
  const endpoints = Array.isArray(body.endpoints)
    ? body.endpoints.filter((e): e is string => typeof e === 'string' && e.startsWith('https://') && e.length < 1024).slice(0, MAX_ENDPOINTS)
    : [];
  const v = body.vapid ?? {};
  if (typeof v.private !== 'string' || typeof v.public !== 'string' || typeof v.subject !== 'string') {
    return json({ error: 'missing VAPID keys' }, 400);
  }
  const hubName = (body.hub_name ?? 'Your primary workstation').slice(0, 64);

  const previous = await loadHub(env);
  await env.DB.prepare(
    `INSERT INTO hub (id, last_ms, hub_name, endpoints, vapid, down_notified) VALUES (1, ?1, ?2, ?3, ?4, 0)
     ON CONFLICT(id) DO UPDATE SET last_ms = ?1, hub_name = ?2, endpoints = ?3, vapid = ?4, down_notified = 0`,
  )
    .bind(Date.now(), hubName, JSON.stringify(endpoints), JSON.stringify({ private: v.private, public: v.public, subject: v.subject }))
    .run();
  return json({ ok: true, was_down: previous?.down_notified === 1 });
}

async function status(env: Env) {
  const row = await loadHub(env);
  const body = row
    ? { last_heartbeat_ms: row.last_ms, down: Date.now() - row.last_ms > DOWN_AFTER_MS }
    : { last_heartbeat_ms: null, down: null };
  return json(body, 200, { ...CORS, 'Cache-Control': 'no-store' });
}

async function check(env: Env) {
  const row = await loadHub(env);
  if (!row || row.down_notified === 1 || Date.now() - row.last_ms <= DOWN_AFTER_MS) return;
  const vapid = JSON.parse(row.vapid) as Vapid;
  const endpoints = JSON.parse(row.endpoints) as string[];
  const results = await Promise.allSettled(endpoints.map((e) => pushEmpty(e, vapid)));
  const sent = results.filter((r) => r.status === 'fulfilled' && r.value >= 200 && r.value < 300).length;
  console.log(`hub quiet for ${Math.round((Date.now() - row.last_ms) / 60000)} min; alerted ${sent}/${endpoints.length} phones`);
  await env.DB.prepare('UPDATE hub SET down_notified = 1 WHERE id = 1').run();
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const { pathname } = new URL(request.url);
    if (request.method === 'OPTIONS') return new Response(null, { status: 204, headers: CORS });
    if (pathname === '/heartbeat' && request.method === 'POST') return heartbeat(request, env);
    if (pathname === '/status' && request.method === 'GET') return status(env);
    return json({ error: 'not found' }, 404);
  },

  async scheduled(_event: ScheduledController, env: Env, ctx: ExecutionContext): Promise<void> {
    ctx.waitUntil(check(env));
  },
} satisfies ExportedHandler<Env>;
