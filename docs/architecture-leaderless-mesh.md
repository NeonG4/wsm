# Plan: leaderless peer-to-peer mesh (no hub, no leader)

Status: design only, nothing implemented. Written 17 Nov 2026. Builds on
`architecture-phone-hub-and-mesh.md` (read that first for current code, files to change, certificates,
dual boot and migration). This doc replaces its section 4.3 (leader election) with a design where
**no node is special**, and adds concrete peer discovery, routing and store-and-forward.

## 0. Key idea: every job belongs to the workstation it's about

The old plan needed a leader because hub.db runs background jobs centrally. Most of them don't need to:

| Job today (on the hub) | Leaderless owner |
|---|---|
| Schedules (lock/shutdown/run at time) | The **target** workstation runs its own schedules from its replicated copy. Offline at fire time = missed, same as today. "wake" schedules: any peer on the same LAN that is online sends WoL, dedup by `(schedule_id, fire_minute)` |
| Queue (when process ends / Claude finishes) | The workstation where the trigger happens watches it locally |
| Alerts, checkups, checks | Each node checks itself; network checks run on every node, alert deduped by `event_id` |
| Stats history | Each node keeps its own; phone/peers fetch it on demand through the mesh |
| Web Push sending | Whichever node raises the event sends it (VAPID keys replicated). Dedup: event_id = hash(origin, kind, key, minute); peers gossip "sent" ids for 10 min, a node holds a push 1 to 3 s (jittered by node id) and skips it if a peer already sent it |
| Watchdog heartbeat | Every node heartbeats with its mesh id; "down" = no node checked in |
| Claude assistant, Siri `/api/s/*`, background agents | Any node with Claude Code; phone picks "assistant host" with fallback order. MCP tools call through the mesh |

Result: no election, no lease, no split-brain double fire for local jobs. Only cross-node events (push,
WoL) need the dedup above, and a rare duplicate notification is harmless.

## 1. Peers and identity

- Peer = `{peer_id (ed25519 pubkey hash), kind: workstation|phone, name, endpoints[], boot?, cert}`.
- Certificates signed by the phone mesh key, exactly as in the earlier plan (section 3).
- Thunderbolt Windows and Thunderbolt Linux share one `peer_id` group: same workstation id, two node
  keys listed in one certificate, never online together. Peers treat whichever boot is up as Thunderbolt.
- The phone is a **client-only peer**: iOS Safari can't listen, so it only dials out. It is a leaf in
  the graph: never a relay, never required.

## 2. Discovery (in order, all run continuously)

1. Seed list from `peers.toml` (saved from every peer seen, with last-good endpoint).
2. Tailscale: `tailscale status --json` every 30 s, probe `https://<host>/api/mesh/hello` on peers
   that have port 7420 served. Works across networks.
3. LAN mDNS: advertise and browse `_wsm._tcp.local` with TXT `id=<peer_id> v=2`. Used when Tailscale is
   down but machines share a LAN.
4. Gossip: each `Hello`/`Gossip` carries the sender's known peers + endpoints, so learning one peer
   teaches you all of them.

A discovered endpoint is only trusted after the mutual signed handshake (cert + challenge signature).

## 3. Connections

- Every workstation listens on 7420 (`/ws/peer`), published with `tailscale serve`.
- With n <= ~8 workstations, aim for **full mesh**: each pair keeps one socket. Tie-break so only one
  dials: the lower peer_id dials, the higher accepts; if the lower one can't reach the higher one
  (NAT, firewall) for 30 s, the higher one dials instead.
- Keepalive ping every 5 s; link dead after 15 s silence (matches `OFFLINE_AFTER_SECS`).
- Reconnect backoff 1, 2, 4 ... 30 s, reset on success. Jitter 0 to 20%.
- The phone opens `/ws/phone` to every workstation endpoint it knows, in parallel, and keeps them all.

## 4. Routing (link-state, tiny graph)

Graph is small, so plain link-state beats distance-vector (no count-to-infinity):

```
every node, on link change or every 10 s:
  LSA = {origin, seq++, links: [{peer, rtt_ms}], ts}; sign; flood to all neighbours
on receiving LSA: if seq > stored[origin].seq: store, re-flood to neighbours except sender
expire LSA after 45 s without refresh -> node gone from graph
route(target) = Dijkstra over current LSAs, cost = rtt_ms + 20 per hop; cache until graph changes
```

Message envelope (protocol v2, `PeerToPeer::Route`):

```
{ msg_id (uuid), src, dst, ttl: 4, hops: [peer_id...], kind: request|response|stream|event,
  req_id?, body: HubToAgent | AgentToHub | term/input frame | event, sig_src }
```

Forwarding rules: if dst == me, handle. Else if direct link to dst, send. Else next hop from route().
Drop if ttl == 0 or me in hops (loop guard). Keep a 60 s LRU of seen msg_ids to drop duplicates.
If the next hop fails mid-send, recompute once and try the next-best path.

The phone picks the entry point itself: direct socket to dst if open, else any open socket (that node
routes it). On timeout (4 s) it retries through a different socket with the same msg_id, so the target
dedups it.

Authorization doesn't change: the **target** runs `handle_request` with its own capability switches,
and checks `src`'s cert (phone or the assistant host acting for the phone). Relays only forward
signed envelopes and can't alter them.

Terminal and input streams: prefer direct; relaying is allowed but adds latency. Frames carry
`session_id`; the session belongs to the target node.

## 5. Offline targets: store-and-forward

- A request to an offline dst (no LSA) returns immediately `{queued: true}` if the caller set
  `queue_if_offline` (default only for the chat assistant's "when it comes back, do X" and for
  notifications), otherwise `offline` as today. Power actions are **never** queued silently.
- Queued messages are stored on the node that received them **and** replicated to one other online
  node (replication factor 2), table `outbox(msg_id, dst, body, created, expires)`, default expiry 24 h.
- When dst's LSA appears, holders deliver; dst dedups by msg_id and acks; the ack is flooded so other
  holders delete their copy.
- Retries for online-but-slow targets: 3 attempts, 2/4/8 s, same msg_id.

## 6. Replicated state

Same as the earlier plan's 4.4, but **multi-master** with no leader: every node accepts writes, each
row carries `(hlc, origin)`, changes are pushed to all neighbours and anti-entropy runs on reconnect
(swap per-origin version vectors, send what the other lacks). Last writer wins per row by HLC.
Append-only tables (agent reports, conversations, history) never conflict.

## 7. Phase plan (each phase is shippable on its own)

1. **Protocol v2 envelope + every agent listens + phone multi-endpoint direct connect.** Hub stays
   on Thunderbolt for background jobs; phone already survives Thunderbolt being down for direct control
   of other machines. Lowest risk, biggest visible win.
2. **Certificates** replace `wsma_` tokens; Thunderbolt dual-boot shares one id.
3. **Peer links, LSA flooding, routing, dedup.** Test matrix below.
4. **Replication** of hub.db (largest, riskiest step; back up hub.db first).
5. **Move jobs to their owners** (table in section 0), drop the central hub. Store-and-forward outbox.
6. Siri stable address (Tailscale Services, or Shortcut tries two URLs).

Deploying the phone app's web changes must happen together with the agent update
in each phase, or the phone loses its connection (protocol version mismatch). Keep v1 compatibility for
one release.

## 8. Test plan

Use 3 to 4 nodes: Thunderbolt (Windows), Lightning-Bolt (mac), and 1 to 2 throwaway agents run with
separate config dirs on one machine (`wsm --config-dir`), plus the phone. A `wsm mesh simulate` mode
with in-process nodes and a fake transport should cover the graph cases in CI.

- Each node down in turn: phone still controls the others; routes recompute within 15 s.
- Partition A|B with phone seeing both: phone reaches both directly; no duplicate pushes > 1 per event.
- Relay: block A<->C directly (firewall rule), command A->C goes via B, hops=[B].
- Thunderbolt reboot Windows -> Linux: same id comes back, no "new workstation" shown.
- Offline target with queue_if_offline: delivered once when it comes back, also if the holder node
  went down meanwhile (second replica).
- Schedules: Lightning-Bolt shutdown schedule fires on Lightning-Bolt with Thunderbolt off.
- Loop/dup: flood with ttl 4, no message processed twice (msg_id LRU).
