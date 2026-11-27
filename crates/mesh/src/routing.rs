//! Link-state routing over a tiny graph (a handful of workstations): every node floods who it's
//! linked to, everyone keeps the latest advert per origin, and routes are Dijkstra over that.
//! An edge counts only when both ends list each other, so a half-dead link is never used.

use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};
use std::cmp::Reverse;
use std::time::{Duration, Instant};

use wsm_protocol::mesh::{HOP_COST_MS, LsaBody};

/// Shortest paths from one node: destination → (first hop, total cost).
type Table = HashMap<String, (String, u32)>;

struct Stored {
    lsa: LsaBody,
    received: Instant,
}

#[derive(Default)]
pub struct Graph {
    lsas: HashMap<String, Stored>,
    /// Cached next hops from `cache_from`, cleared whenever the graph changes.
    cache: Option<(String, Table)>,
}

impl Graph {
    /// Keep `lsa` if it's newer than what we have from its origin. Returns whether it was kept.
    pub fn insert(&mut self, lsa: LsaBody, now: Instant) -> bool {
        if let Some(old) = self.lsas.get(&lsa.origin)
            && old.lsa.seq >= lsa.seq
        {
            return false;
        }
        self.lsas.insert(lsa.origin.clone(), Stored { lsa, received: now });
        // Even RTT-only changes move costs; recomputing a handful of nodes is cheap.
        self.cache = None;
        true
    }

    /// Forget adverts not refreshed within `max_age`. Returns the origins that went away.
    pub fn expire(&mut self, now: Instant, max_age: Duration, keep: &str) -> Vec<String> {
        let gone: Vec<String> = self
            .lsas
            .iter()
            .filter(|(origin, s)| origin.as_str() != keep && now.duration_since(s.received) > max_age)
            .map(|(o, _)| o.clone())
            .collect();
        for o in &gone {
            self.lsas.remove(o);
        }
        if !gone.is_empty() {
            self.cache = None;
        }
        gone
    }

    pub fn remove(&mut self, origin: &str) {
        if self.lsas.remove(origin).is_some() {
            self.cache = None;
        }
    }

    pub fn get(&self, origin: &str) -> Option<&LsaBody> {
        self.lsas.get(origin).map(|s| &s.lsa)
    }

    pub fn origins(&self) -> impl Iterator<Item = &LsaBody> {
        self.lsas.values().map(|s| &s.lsa)
    }

    /// Edges `a → b` that both ends confirm, with `a`'s measured cost.
    fn neighbours(&self, a: &str) -> Vec<(String, u32)> {
        let Some(sa) = self.lsas.get(a) else { return Vec::new() };
        sa.lsa
            .links
            .iter()
            .filter(|l| self.lsas.get(&l.peer).is_some_and(|sb| sb.lsa.links.iter().any(|back| back.peer == a)))
            .map(|l| (l.peer.clone(), l.rtt_ms.max(1) + HOP_COST_MS))
            .collect()
    }

    /// Shortest paths from `from`: destination → (first hop, total cost).
    fn table(&mut self, from: &str) -> &Table {
        if self.cache.as_ref().is_none_or(|(f, _)| f != from) {
            let mut best: Table = HashMap::new();
            let mut heap = BinaryHeap::new();
            let mut done: HashSet<String> = HashSet::new();
            done.insert(from.to_string());
            for (n, c) in self.neighbours(from) {
                heap.push(Reverse((c, n.clone(), n)));
            }
            while let Some(Reverse((cost, node, first))) = heap.pop() {
                if !done.insert(node.clone()) {
                    continue;
                }
                best.insert(node.clone(), (first.clone(), cost));
                for (n, c) in self.neighbours(&node) {
                    if !done.contains(&n) {
                        heap.push(Reverse((cost + c, n, first.clone())));
                    }
                }
            }
            self.cache = Some((from.to_string(), best));
        }
        &self.cache.as_ref().expect("just filled").1
    }

    /// The neighbour of `from` to send to for `dst`, if `dst` is reachable.
    pub fn next_hop(&mut self, from: &str, dst: &str) -> Option<String> {
        self.table(from).get(dst).map(|(first, _)| first.clone())
    }

    /// Next best first hop for `dst` that isn't `avoid` (after `avoid` failed mid-send).
    pub fn next_hop_avoiding(&mut self, from: &str, dst: &str, avoid: &str) -> Option<String> {
        let mut copy = Graph { lsas: HashMap::new(), cache: None };
        for (k, s) in &self.lsas {
            let mut lsa = s.lsa.clone();
            if k == from {
                lsa.links.retain(|l| l.peer != avoid);
            }
            copy.lsas.insert(k.clone(), Stored { lsa, received: s.received });
        }
        copy.next_hop(from, dst)
    }

    /// Everyone reachable from `from`, with their hop count (`from` itself is 0).
    pub fn hops_from(&mut self, from: &str) -> BTreeMap<String, u32> {
        let mut out = BTreeMap::new();
        out.insert(from.to_string(), 0);
        let mut frontier = vec![from.to_string()];
        let mut depth = 0;
        while !frontier.is_empty() {
            depth += 1;
            let mut next = Vec::new();
            for a in frontier {
                for (b, _) in self.neighbours(&a) {
                    if let std::collections::btree_map::Entry::Vacant(v) = out.entry(b.clone()) {
                        v.insert(depth);
                        next.push(b);
                    }
                }
            }
            frontier = next;
        }
        out
    }
}

/// Recently seen keys, forgotten after a while (duplicate and loop guard).
pub struct Seen {
    max_age: Duration,
    at: HashMap<String, Instant>,
}

impl Seen {
    pub fn new(max_age: Duration) -> Self {
        Self { max_age, at: HashMap::new() }
    }

    /// True the first time `key` is seen within `max_age`.
    pub fn first(&mut self, key: &str, now: Instant) -> bool {
        if self.at.get(key).is_some_and(|t| now.duration_since(*t) < self.max_age) {
            return false;
        }
        self.at.insert(key.to_string(), now);
        true
    }

    pub fn sweep(&mut self, now: Instant) {
        let max = self.max_age;
        self.at.retain(|_, t| now.duration_since(*t) < max);
    }

    pub fn len(&self) -> usize {
        self.at.len()
    }

    pub fn is_empty(&self) -> bool {
        self.at.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wsm_protocol::mesh::LinkInfo;

    fn lsa(origin: &str, seq: u64, links: &[(&str, u32)]) -> LsaBody {
        LsaBody {
            origin: origin.into(),
            seq,
            links: links.iter().map(|(p, r)| LinkInfo { peer: (*p).into(), rtt_ms: *r }).collect(),
            ts_ms: 0,
            endpoint: None,
        }
    }

    #[test]
    fn routes_take_the_cheapest_confirmed_path() {
        let now = Instant::now();
        let mut g = Graph::default();
        // a-b-c line, plus a slow direct a-c link.
        g.insert(lsa("a", 1, &[("b", 5), ("c", 500)]), now);
        g.insert(lsa("b", 1, &[("a", 5), ("c", 5)]), now);
        g.insert(lsa("c", 1, &[("b", 5), ("a", 500)]), now);
        assert_eq!(g.next_hop("a", "c").as_deref(), Some("b"));
        assert_eq!(g.next_hop("a", "b").as_deref(), Some("b"));
        // b loses c: a goes direct.
        g.insert(lsa("b", 2, &[("a", 5)]), now);
        assert_eq!(g.next_hop("a", "c").as_deref(), Some("c"));
        assert_eq!(g.next_hop_avoiding("a", "c", "c"), None);
    }

    #[test]
    fn one_sided_links_and_old_adverts_are_ignored() {
        let now = Instant::now();
        let mut g = Graph::default();
        g.insert(lsa("a", 5, &[("b", 1)]), now);
        g.insert(lsa("b", 5, &[]), now);
        assert_eq!(g.next_hop("a", "b"), None);
        assert!(!g.insert(lsa("b", 4, &[("a", 1)]), now));
        assert!(g.insert(lsa("b", 6, &[("a", 1)]), now));
        assert_eq!(g.next_hop("a", "b").as_deref(), Some("b"));
        assert_eq!(g.hops_from("a").get("b"), Some(&1));
    }

    #[test]
    fn adverts_expire() {
        let t0 = Instant::now();
        let mut g = Graph::default();
        g.insert(lsa("a", 1, &[("b", 1)]), t0);
        g.insert(lsa("b", 1, &[("a", 1)]), t0);
        let gone = g.expire(t0 + Duration::from_secs(50), Duration::from_secs(45), "a");
        assert_eq!(gone, vec!["b".to_string()]);
        assert_eq!(g.next_hop("a", "b"), None);
    }

    #[test]
    fn seen_drops_repeats_until_they_age_out() {
        let t0 = Instant::now();
        let mut s = Seen::new(Duration::from_secs(60));
        assert!(s.first("x", t0));
        assert!(!s.first("x", t0 + Duration::from_secs(10)));
        assert!(s.first("x", t0 + Duration::from_secs(61)));
        s.sweep(t0 + Duration::from_secs(200));
        assert!(s.is_empty());
    }
}
