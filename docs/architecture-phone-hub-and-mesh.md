# Plan: phone-led hub with a workstation mesh

Status: proposal only, nothing implemented. Written 17 Nov 2026 from the code at HEAD.

## 0. TL;DR

- Today one computer (Thunderbolt, Windows) runs `wsm_hub` in-process. If it's off, everything is off:
  the phone, Siri, schedules, the queue, alerts and Claude.
- **Hard constraint:** the phone app is a PWA in iOS Safari. It can't listen for connections, can't
  run while it's in the background (iOS suspends its sockets, which `hub.svelte.ts` already works around),
  can't run `claude -p`, and can't send Web Push to itself. A native iOS app would also be suspended in
  the background. So the phone **can't be the always-on hub** for schedules, the queue, alerts,
  watchdog heartbeats, stats history, Claude or background agents.
- **Recommendation: flip the two modes.**
  1. **Phone-led (what the phone is good at):** the phone is the root of trust and the coordinator
     while it's open. It holds the mesh's membership key, decides who joins, and can talk **directly**
     to every workstation, so no single computer has to be up for the app to work.
  2. **Workstation mesh (always on):** every agent can do the hub's job. The online agents elect one
     **duty leader** with a lease. The leader runs the background jobs, and any agent relays requests.
     When the leader goes down, another takes over within about 15 s. "Mode switching" just means
     choosing the leader again.
- Thunderbolt's two boots (Windows / Linux) become **one workstation with one id**, so they never
  show up as two machines or block each other.

## 1. Current architecture (as built)

```
 iPhone PWA (Cloudflare-hosted static app)            Cloudflare Worker "watchdog"
   |  HTTPS REST /api/*  +  WSS /ws/phone,/ws/term,/ws/input     ^ heartbeat every 60 s
   |  (Tailscale: https://thunderbolt.<tailnet>.ts.net)          | (endpoints + VAPID keys)
   v                                                             |
 +--------------------- Thunderbolt (role = primary) -----------+-----------+
 | wsm agent process                                                        |
 |  ├─ wsm_hub::run  (axum on 127.0.0.1:7420, `tailscale serve` publishes it)|
 |  │    state.rs   Registry {id -> view, conn tx}, pending requests,        |
 |  │               terminal routes; authorize_agent (in-memory secret for   |
 |  │               primary, hashed wsma_ join tokens for secondaries)       |
 |  │    store.rs   hub.db (SQLite): phones, push subs, VAPID, keys, sched., |
 |  │               queue, history, memories, passkeys, groups, checks...    |
 |  │    tasks      alerts, scheduler, queue, checkups, checks, watchdog,    |
 |  │               expiry sweeper; assistant (claude -p + /mcp), agents     |
 |  └─ connection.rs: the in-process agent dials ws://127.0.0.1:7420/ws/agent  |
 +--------------------------------------------------------------------------+
         ^ WSS /ws/agent (Hello{token,info,caps} -> Welcome; JSON + binary term frames)
         |
   Lightning-Bolt (role = secondary, hub_url = wss://thunderbolt.../ws/agent, token wsma_...)
```

Main facts from the code:
- `agent/main.rs::agent_main`: `Role::Primary` spawns `wsm_hub::run` with a fresh in-memory token, and
  then connects its own agent to it. `Role::Secondary` only runs `connection::run`.
- Agents only make **outgoing** connections to one `hub_url`, with backoff up to 30 s. They check every
  request against their own capability switches (`handle_request`), so the hub isn't trusted with
  permissions. That's a big help for a mesh.
- `Hub::request` gives every request a number, sends it down the agent's socket, and waits up to 10 s
  on a oneshot channel. `resolve` checks that the answer came from the workstation that was asked.
- Presence: heartbeat every 5 s and stats every 2 s. After 15 s without either, the workstation is
  marked `Lost` (`OFFLINE_AFTER_SECS`).
- Identity: `claim_identity` keeps the primary's id for the primary (`kv primary_id`), and ties each
  join token to the first id that connects with it.
- The hub can only be moved by hand: `wsm hub export/import` (hub_move.rs), plus pointing each phone at
  the new address ("Hub address" in Settings → `hub.moveHub`).
- The phone (`web/src/lib/hub.svelte.ts`) knows **one** `hubUrl` and one token. It reconnects with
  backoff, and asks the watchdog whether the hub is down or just unreachable from the phone.
- All long-lived state is in **one SQLite file** on the primary. That's the real single point of failure.

## 2. What the phone can and can't do

| Duty | Phone (PWA) | Why |
|---|---|---|
| Trust root: approve joins, sign membership, revoke | Yes | Short, interactive, protected by Face ID (passkey already exists) |
| Show the live state of every workstation | Yes, while open | Can open a WebSocket to each agent directly |
| Send commands to a workstation | Yes, while open | Direct to that agent, or through any relay |
| Choose which computer is the leader (manual override) | Yes | One API call |
| Schedules, queue, "notify when done", alerts | **No** | Must run while the phone is asleep |
| Web Push sender, watchdog heartbeats | **No** | Push has to come from a server |
| Claude / Siri `/api/s/*`, background agents | **No** | `claude -p` runs on a computer. Siri needs an HTTPS endpoint |
| Long-term stats history | **No** | Needs continuous collection |

So "phone as hub" means **phone as control plane** (trust plus live routing while it's open). The
**data plane and background jobs** live in the workstation mesh. If you want them fully off your own
computers, see the alternative in section 8.

## 3. Mode A: phone-led

```
              iPhone (open)
   /ws/phone  /     |     \   one socket per online workstation
             v      v      v
     Thunderbolt  Lightning-Bolt  (any other)
     (Win or Linux boot, same id)
```

- Each phone stores **mesh settings** instead of one hub URL:
  `{ meshId, endpoints: [ "https://thunderbolt.<tn>.ts.net", "https://lightning-bolt.<tn>.ts.net", ... ], deviceToken, phoneKey }`.
  The list is refreshed from whichever agent answers (`GET /api/mesh`).
- When the app opens, it connects to **every** endpoint at the same time. The first good socket provides
  the snapshot (the merged registry from the leader, see section 4). The other sockets are kept as hot
  standbys, and as direct paths when the leader can't reach a workstation.
- Requests go to the leader, which relays them. If the leader times out, the app retries **directly**
  on the target workstation's endpoint. Every agent serves the same `/api/workstations/{id}/...` routes.
  For its own id it answers locally. For another id it relays over the mesh.
- The phone is the root of trust:
  - On first set-up the phone creates a **mesh signing key** (WebCrypto ECDSA P-256, non-extractable,
    in IndexedDB, used only after a passkey check). Its public half is the mesh id.
  - Adding a workstation: the phone signs a **membership certificate**
    `{workstation_id, node_pubkey, name, hub_capable, issued_at}`, and the agent presents it to its peers.
    This replaces `wsma_` join tokens and the special in-memory primary secret.
  - Revoking: the phone signs a revocation, and peers pass it on to each other.
  - Back-up: the key must be exportable (with a passphrase) so a lost phone doesn't lock you out. You
    can also add a second phone as a co-signer.

Pseudocode (web):

```ts
async function connectMesh() {
  const sockets = mesh.endpoints.map(url => openPhoneSocket(url));       // in parallel
  const first = await Promise.any(sockets.map(s => s.snapshot));          // fastest answer wins
  state.workstations = first.workstations; state.leader = first.leader;
}
async function request(wsId, path, init) {
  try   { return await api(leaderUrl(), `/api/workstations/${wsId}${path}`, init, {timeout: 4000}); }
  catch { return await api(endpointOf(wsId), `/api/workstations/${wsId}${path}`, init); } // direct
}
```

## 4. Mode B: workstation mesh (always on)

### 4.1 Discovery
1. **Tailscale first** (already used: `agent/tailscale.rs`): `tailscale status --json` lists peers.
   Agents probe `https://<peer>/api/mesh/hello` on the tailnet. This works across networks, with no
   multicast.
2. **LAN fallback**: mDNS `_wsm._tcp.local` on the LAN, for when Tailscale is down but the machines
   share a network.
3. **Seed list**: every membership certificate the phone signs carries the current endpoint list, and
   agents save peers they've seen in `peers.toml`.

### 4.2 Transport
Each agent now **listens** (today only the primary does). It serves the hub router on 7420, published
with `tailscale serve`. Peers keep one WebSocket each, `/ws/peer`, authenticated both ways: each side
signs a challenge with its node key and shows its membership certificate. With 2 to 5 machines a full
mesh is cheap (n·(n−1)/2 links).

### 4.3 Leader ("duty hub") election, lease-based
Raft needs a majority. With 2 to 3 machines that often means "nothing works when one is off", so use a
**lease plus priority** scheme and handle the rare split brain safely:

```
every 2 s each hub-capable node gossips {id, priority, term, leader_id, lease_until, state_version}
priority: user-set (default Thunderbolt 100, Lightning-Bolt 50, laptop on battery −30)

on tick:
  if I am leader:  renew lease_until = now + 15 s; gossip it
  else if no valid lease seen for 15 s:
       candidate = highest (priority, state_version, id) among peers alive in the last 10 s
       if candidate == me: term += 1; become leader; announce {term, lease}
  on hearing a leader with higher term (or same term, higher priority): step down
  phone override: POST /api/mesh/leader {id} signed by the phone -> term += 1 for that id
```

Leader-only tasks, started and stopped by `on_leadership_change`: scheduler, queue, alerts engine,
checkups, network checks, watchdog heartbeat, stats-history writer, and push sending.
Every node: its own agent duties, serving the API, relaying, and the Claude assistant if it has Claude
Code installed and is the chosen assistant host. Requests go to the leader, which may hand them off.

To avoid running a job twice during a split brain, schedule and queue rows carry a
`fired_by_term` / `fired_at` mark. A node marks a row in its own store before acting. When two stores
merge (4.4), the higher term wins and any duplicate fire is logged. At worst a schedule fires twice once
in a rare partition. Power actions get a short re-check: the leader confirms it still holds the lease
right before sending shutdown or restart.

### 4.4 Replicated state (what `hub.db` holds today)
- Each node keeps a full copy of `hub.db`, with two extra columns on every replicated table:
  `hlc` (a hybrid logical clock) and `origin` (node id). There's also a `changes` table:
  `(hlc, origin, table, key, op, row_json)`.
- Replication: the leader streams its changes to followers, and followers send their local writes (for
  example a phone paired through them) to the leader. On reconnect, peers swap `state_version` and fill
  in what the other is missing. Conflicts are settled per row, last writer wins by HLC. This is fine
  because these rows are almost all user-created settings.
- What replicates: phones and push subscriptions, **the VAPID key pair** (so any leader can push and the
  phone's subscriptions keep working), Shortcuts keys (hashed), passkeys, schedules, queue, groups,
  checks, Claude memories, agent reports, workstation registry, update manifests and files.
- What doesn't: live sockets, pending requests, terminal sessions (they belong to the node that owns
  the shell, and the phone reconnects there), and stats history. Stats history is written by the leader
  and backfilled best-effort. An hour lost during a fail-over is acceptable.

### 4.5 Relaying commands
```
phone -> any node N : POST /api/workstations/W/control
N: if W == me -> handle locally (capability check as today)
   elif have /ws/peer to W -> send PeerMsg::Relay{req_id, origin_phone, inner: HubToAgent}
   elif leader has it -> forward to leader (max 2 hops, carry hop count, drop at 3)
W: runs handle_request(inner, caps) exactly as today, answers PeerMsg::RelayResult
```
Every agent still checks its own switches (`handle_request` and `caps.for_ai()`), so a relay node can't
gain access it doesn't have. Terminal and input streams relay the same way (binary frames tagged with
session ids). Phones prefer a direct socket for these.

### 4.6 Switching back to phone-led
There's no separate mode flag. The phone being reachable and open just adds a direct path and the
ability to sign. When the phone comes back after being away, it reads `GET /api/mesh` from any node and
shows who's leader. It can also re-sign a pending join, revocation or leader override that was waiting
for it (stored as "waiting for phone").

## 5. Thunderbolt's dual boot

- Windows and Linux boots of Thunderbolt use **the same `id`, name and node key**. That's safe because
  they can never run at the same time. Today the Linux boot would be rejected: it would have to join as a
  secondary, and `claim_identity` refuses the primary's id.
- How: on first Linux run, `wsm mesh adopt <id>` asks the phone to sign a membership certificate for the
  same id with a second node key. The certificate lists both keys, plus `boot: "windows" | "linux"`.
  `WorkstationInfo` gets `boot` and `os` per connection, so the app can show "Thunderbolt (Linux)".
- Config paths differ per OS (`%APPDATA%\wsm\...` vs `~/.config/workstationmanager/`). Optional: keep a
  shared `wsm-identity.toml` on a partition both can read (an NTFS data drive), so both boots read the
  same id. Without it, `adopt` is a one-time step.
- Tailscale: both boots should use the **same Tailscale machine name** ("thunderbolt") if possible, or the
  phone's endpoint list holds both. With the mesh, either boot can be the leader (Linux could run the
  hub as a systemd service, `wsm service install`).
- Saved commands, Claude Code hooks and capability switches stay **per boot** (they're OS-specific).
  The phone shows the switches of whichever boot is up.

## 6. Files to change

Protocol (`crates/protocol`)
- `lib.rs`: `PROTOCOL_VERSION` 1 → 2. In `WorkstationInfo`, replace `is_primary` with `hub_capable`,
  `priority` and `boot`. Keep `is_primary` as a computed alias ("is leader now") for one version.
- `messages.rs`: new `PeerToPeer` enum (`Hello{cert, sig}`, `Gossip{...}`, `Lease{term, until}`,
  `Changes{...}`, `Relay{req_id, hops, inner}`, `RelayResult{...}`, `Revocation{...}`). `HubToPhone`
  gets `Mesh{leader, members, mode}`. `PhoneToHub` gets signed admin messages.
- New `mesh.rs`: certificates, signing and checking (ed25519 for nodes, P-256 for the phone, because of
  WebCrypto), and the HLC.

Hub (`crates/hub`)
- `lib.rs::run`: always runs on every node. Leader-only tasks start and stop when leadership changes,
  instead of at start-up. New routes: `/ws/peer`, `/api/mesh`, `/api/mesh/leader`, `/api/mesh/join`.
- `state.rs`: `authorize_agent` and `claim_identity` move to certificate checks (no more
  `local_agent_token` or `primary_id`). `agent_tx` returns either a local socket or a peer relay.
  `request_with_timeout` works across hops. The registry merges gossip.
- `agent_ws.rs`: also accepts peers. The in-process agent becomes a direct call (no loopback socket needed).
- `store.rs`: HLC/origin columns, the `changes` table, merge, and migration of the existing `hub.db`.
- `scheduler.rs`, `queue.rs`, `alerts.rs`, `checks.rs`, `checkups.rs`, `history.rs`, `watchdog.rs`:
  run only on the leader, with the `fired_by_term` guard. Watchdog heartbeats are keyed by mesh id and
  include the leader's name.
- `push.rs`: VAPID keys come from replicated state.
- `api.rs`, `siri.rs`, `groups.rs`, `term_ws.rs`, `input_ws.rs`, `claude_remote.rs`, `updates.rs`,
  `wol.rs`: use the relay path. Wake-on-LAN should be sent from a node on the same LAN as the target.
- `assistant.rs`, `mcp.rs`, `agents.rs`, `coding.rs`: run on the assistant host (a setting, default the
  leader if it has Claude Code). MCP tools call through the relay. Conversations and agent reports
  replicate.
- `webauthn.rs`: passkeys replicate. The phone-signature check is added here.

Agent (`crates/agent`)
- `main.rs::agent_main`: no Primary/Secondary split. Always start the hub (member mode) plus the local
  agent. New commands `wsm mesh status|adopt|leave|priority`. `hub export/import` stays for one release
  as a migration tool.
- `config.rs`: `role` and `hub_url`/`token` become `mesh: {id, node_key_path, cert, peers, priority,
  hub_capable}`. The old fields are read once for migration.
- `connection.rs`: the loop goes from "dial one hub_url" to "local hub in-process, plus peer links
  managed by the mesh". `handle_request` doesn't change (good).
- `pairing.rs`: `add-workstation`/`join` become a join request that the phone approves. `pair` gives
  the phone the mesh certificate and endpoint list.
- `tailscale.rs`: peer discovery and making sure `tailscale serve` is running on every node.
- `settings.rs` / `settings.html`: show the mesh, leader and priority, and "this boot is Thunderbolt".
- `hub_move.rs`: mostly retired, since every node already has the state.

Web (`web/src/lib`)
- `hub.svelte.ts`: multiple endpoints, parallel connect, leader tracking, direct-path retry, mesh status.
- `settings.ts`: `hubUrl` becomes `endpoints[]` plus `meshId`. Migrate the old single URL.
- `protocol.ts`: mirror the new types. New `mesh.svelte.ts`: phone signing key, approving joins,
  revocation, leader override, key back-up.
- UI: a "Mesh" card on the home screen (who's leader, who relays) and an approve-join prompt.

Workers
- `workers/watchdog`: store heartbeats per mesh (any leader). "Down" now means **no node** has checked in.

## 7. Breaking changes and migration

Breaking:
1. Protocol v2. Old agents get rejected at hello, so update all agents together. The existing signed
   update feature can push v2 to Lightning-Bolt first, then Thunderbolt.
2. `wsma_` join tokens and the in-memory primary secret go away. Each workstation needs a phone-signed
   certificate once.
3. `hub.db` schema migration (new columns and the changes table). Back it up first.
4. The phone's settings format changes (`hubUrl` becomes a list). There's an automatic migration in the app.
5. Siri Shortcuts and widgets call one fixed URL (`/api/s/...`). Shortcuts can't fail over. Options:
   (a) keep pointing at Thunderbolt and accept that Siri needs it up, (b) give the mesh one stable
   address that moves with the leader (Tailscale's "Services" feature, a virtual address you can serve
   from several machines; worth checking it fits), or (c) have the Shortcut try two URLs.
6. `is_primary` changes meaning (sort order, "primary first").

Migration steps:
1. Back up `hub.db` (`wsm hub export`).
2. Ship v2 with a **compatibility hub**: Thunderbolt starts as leader with priority 100 and imports the
   old `hub.db`. The phone creates the mesh key and signs Thunderbolt's certificate (Face ID).
3. Lightning-Bolt updates and sends a join request. The phone approves it, and its old token is retired.
4. Boot Thunderbolt into Linux, install wsm, run `wsm mesh adopt <thunderbolt-id>`, and approve on the phone.
5. Test the fail-over: shut down Thunderbolt and check that Lightning-Bolt becomes leader within about
   15 s, that schedules and alerts keep working, and that the phone still connects.
6. Remove the v1 compatibility code in the next release.

## 8. Alternative worth comparing: a cloud relay

The user already runs Cloudflare Workers. A **Durable Object** could be the always-on rendezvous and
queue: agents and phones all dial out to it, it holds the replicated settings, and it runs schedules and
push. That removes elections entirely and makes "phone or any workstation" work everywhere. The costs:
your data and commands go through Cloudflare (today everything stays on Tailscale), you'd need
end-to-end encryption to keep that private, and Claude still has to run on a workstation. It's simpler
to build than a mesh, but less private.

## 9. Rough size
- Protocol, certificates and HLC: medium. Election and leader-only tasks: medium. Store replication:
  **large** (the riskiest part). Relay routing: medium. Phone multi-endpoint plus trust UI: medium.
  Dual-boot adopt: small.
- Suggested phases: (1) phone multi-endpoint plus direct-to-agent (every agent serves the API) →
  (2) certificates in place of tokens, plus dual-boot adopt → (3) replication → (4) election and
  leader-only tasks → (5) Siri stable address.
