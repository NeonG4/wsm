// Turns the app's REST calls for one workstation into mesh requests, so the same screens keep
// working when the hub is down: the request goes to the workstation itself (directly, or
// through another workstation), which checks it against its own switches.
//
// Only calls that map 1:1 onto a workstation request are here. Everything else (schedules,
// the queue, Claude, terminals, background commands) still needs the hub.

import type { MeshRequest } from './protocol';

export interface MeshRoute {
  /** The workstation to ask. */
  dst: string;
  request: MeshRequest;
  /** Turn the workstation's answer into what the REST route would have returned. */
  out: (answer: { type: string; [k: string]: unknown }) => unknown;
  timeoutMs: number;
}

/** A refusal or failure from the workstation, as the REST route would report it. */
export class RouteError extends Error {
  constructor(
    public status: number,
    message: string,
  ) {
    super(message);
  }
}

type Answer = { type: string; [k: string]: unknown };

/** `{Ok: v}` → v; `{Err: m}` and `error` answers throw like the hub's REST routes do. */
function result(a: Answer): unknown {
  if (a.type === 'error') throw new RouteError(403, String(a.message ?? 'refused'));
  const r = a.result as { Ok?: unknown; Err?: string } | undefined;
  if (r && 'Err' in r) throw new RouteError(409, String(r.Err));
  return r ? r.Ok : undefined;
}

function field(name: string) {
  return (a: Answer) => {
    if (a.type === 'error') throw new RouteError(403, String(a.message ?? 'refused'));
    return a[name];
  };
}

function body(init: RequestInit): Record<string, unknown> {
  try {
    return typeof init.body === 'string' ? JSON.parse(init.body) : {};
  } catch {
    return {};
  }
}

const QUICK = 30_000;
const SLOW = 150_000;

/** The mesh version of `path`, or null if it needs the hub. */
export function meshRoute(path: string, init: RequestInit = {}): MeshRoute | null {
  const url = new URL(path, 'https://x');
  const m = url.pathname.match(/^\/api\/workstations\/([^/]+)\/(.+)$/);
  if (!m) return null;
  const dst = decodeURIComponent(m[1]);
  const rest = m[2];
  const method = (init.method ?? 'GET').toUpperCase();
  const agent = (request: Record<string, unknown> & { type: string }, out: MeshRoute['out'], timeoutMs = QUICK): MeshRoute => ({
    dst,
    request: { type: 'agent', request: { request_id: 1, ...request } },
    out,
    timeoutMs,
  });
  const b = body(init);

  if (method === 'GET' && rest === 'processes') return agent({ type: 'list_processes' }, field('processes'));
  const kill = rest.match(/^processes\/(\d+)\/kill$/);
  if (method === 'POST' && kill) return agent({ type: 'kill_process', pid: Number(kill[1]) }, (a) => void result(a));
  if (method === 'POST' && rest === 'control') return agent({ type: 'control', control: b, requested_by: null }, (a) => void result(a));
  if (method === 'GET' && rest === 'apps') return agent({ type: 'list_apps' }, result);
  if (method === 'POST' && rest === 'apps/launch')
    return agent({ type: 'launch_app', id: String(b.id ?? ''), requested_by: null }, (a) => ({ name: result(a) }));
  if (method === 'GET' && rest === 'location') return agent({ type: 'get_location', requested_by: null }, result);
  if (method === 'GET' && rest === 'media') return agent({ type: 'get_media' }, result);
  if (method === 'GET' && rest === 'activity') return agent({ type: 'get_activity' }, field('lines'));
  if (method === 'GET' && rest === 'commands') {
    const detail = url.searchParams.has('detail');
    return agent({ type: 'list_commands' }, (a) => {
      const names = field('commands')(a) as string[];
      const params = (a.params ?? {}) as Record<string, string[]>;
      return detail ? names.map((name) => ({ name, params: params[name] ?? [] })) : names;
    });
  }
  if (method === 'POST' && rest === 'commands/run')
    return agent(
      { type: 'run_command', name: String(b.name ?? ''), args: b.args ?? {}, requested_by: null, background_run: null },
      result,
      SLOW,
    );
  if (method === 'GET' && rest === 'services') return agent({ type: 'list_services' }, result, SLOW);
  if (method === 'POST' && rest === 'services/action')
    return agent({ type: 'service_action', kind: b.kind, id: b.id, action: b.action, requested_by: null }, (a) => void result(a), SLOW);
  if (method === 'GET' && rest === 'hud') return agent({ type: 'hud', op: { op: 'read' }, requested_by: '' }, result);
  if (method === 'PUT' && rest === 'hud') return agent({ type: 'hud', op: { op: 'set_enabled', on: !!b.on }, requested_by: '' }, result);
  if (method === 'GET' && rest === 'clipboard') return agent({ type: 'get_clipboard' }, (a) => ({ text: result(a) ?? null }));
  if (method === 'PUT' && rest === 'clipboard')
    return agent({ type: 'set_clipboard', text: String(b.text ?? '') }, (a) => void result(a));
  if (method === 'GET' && rest === 'files') return agent({ type: 'list_dir', path: url.searchParams.get('path') ?? '' }, result);
  return null;
}
