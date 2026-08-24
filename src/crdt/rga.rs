//! RGA — Replicated Growable Array (sequence CRDT for collaborative text).
//!
//! Elements are identified by their creation dot and linked through an
//! **origin**: the element they were inserted after (or the virtual HEAD).
//! This gives the classic RGA properties:
//!
//! * Concurrent inserts after the same origin become siblings, ordered by a
//!   deterministic total order on their creation dots — every replica agrees.
//! * An insert whose origin is concurrently deleted still lands: the dead
//!   element acts as an anchor, so the insertion appears right after the
//!   position where the deleted character used to be (interleaving avoidance).
//! * Deletion marks the element with a removal dot (an OR-set-style
//!   observed-remove tombstone).
//!
//! ## Why elements are never structurally deleted (invariant I5)
//!
//! A naive "GC the tombstoned element once its removal is causally stable"
//! is **unsound**, and the failure mode is subtle: suppose replica R inserts
//! element X *after* element N. Concurrently N is deleted. R has not yet seen
//! the deletion. Even after N's removal dot becomes causally stable — meaning
//! every replica has acknowledged observing it — R's insert X may still be in
//! flight (causal delivery only orders X after N's *creation*, not after the
//! concurrent *deletion*). If any replica had structurally removed N, X
//! arrives dangling. Therefore tombstoned elements are retained forever as
//! anchors. What GC *can* safely do, once the removal is stable:
//!
//! 1. **Payload drop** — discard the character/value (the bulky part);
//! 2. **Run compaction** — collapse maximal runs of fully-collected siblings
//!    sharing an origin into a single anchor, recording alias mappings so
//!    late operations referencing any absorbed element still resolve
//!    deterministically.
//!
//! Origins are stored raw and resolved at traversal time through the current
//! alias table; this keeps application of late operations deterministic even
//! when different replicas hold different compaction states mid-flight.

use crate::clock::VClock;
use crate::crdt::{Merge, Replicated};
use crate::id::Dot;
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgaNode<T> {
    /// Unique identity == creation dot.
    pub create: Dot,
    /// Element this was inserted after (raw; resolve through alias table).
    pub origin: Dot,
    /// Payload; `None` once GC has collected this tombstone's payload.
    pub val: Option<T>,
    /// Removal events observed for this element. Empty ⇒ live (unless
    /// `collected`, i.e. GC already collapsed this tombstone).
    pub tomb_dots: BTreeSet<Dot>,
    /// Set when GC found a stable removal: element is permanently dead and
    /// its payload dropped. Kept solely as a positional anchor.
    pub collected: bool,
}

impl<T> RgaNode<T> {
    fn live(&self) -> bool {
        !self.collected && self.tomb_dots.is_empty()
    }
}

/// Deterministic sibling order: higher counter first (later local inserts sit
/// closer to their origin), ties by actor id. Any fixed total order works for
/// convergence; this one is conventional for RGA.
fn sib_key(create: &Dot) -> (std::cmp::Reverse<u64>, crate::id::ReplicaId) {
    (std::cmp::Reverse(create.ctr), create.actor)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rga<T: Clone + PartialEq> {
    pub nodes: BTreeMap<Dot, RgaNode<T>>,
    /// Absorbed element -> representative anchor of its compacted run.
    /// Replicated eagerly (it is small); resolved at traversal time.
    pub aliases: BTreeMap<Dot, Dot>,
}

impl<T: Clone + PartialEq> Rga<T> {
    pub fn new() -> Self {
        Rga {
            nodes: BTreeMap::new(),
            aliases: BTreeMap::new(),
        }
    }

    /// Insert `val` after `origin` (Dot::HEAD = beginning), identified by the
    /// freshly allocated dot `d`.
    pub fn insert_after(&mut self, d: Dot, origin: Dot, val: T) -> Dot {
        debug_assert!(origin.is_head() || self.resolve(origin).is_some());
        self.nodes.insert(
            d,
            RgaNode {
                create: d,
                origin,
                val: Some(val),
                tomb_dots: BTreeSet::new(),
                collected: false,
            },
        );
        d
    }

    /// Observed-remove deletion. Returns false if the element is unknown or
    /// already collected. Multiple concurrent removals are recorded (any one
    /// suffices to kill the element; GC needs only one to be stable).
    pub fn delete(&mut self, id: Dot, rd: Dot) -> bool {
        match self.nodes.get_mut(&id) {
            Some(n) => {
                if n.collected {
                    return false;
                }
                n.tomb_dots.insert(rd);
                true
            }
            None => false,
        }
    }

    /// Resolve an element id through compaction aliases. Real nodes win over
    /// aliases (a lagging replica's merge may resurrect a node temporarily).
    pub fn resolve(&self, mut id: Dot) -> Option<Dot> {
        let mut hops = 0usize;
        loop {
            if self.nodes.contains_key(&id) {
                return Some(id);
            }
            match self.aliases.get(&id) {
                Some(next) => {
                    id = *next;
                    hops += 1;
                    debug_assert!(hops < 10_000, "alias cycle");
                    if hops >= 10_000 {
                        return None;
                    }
                }
                None => return None,
            }
        }
    }

    /// Materialize live contents in order.
    pub fn materialize(&self) -> Vec<(Dot, T)>
    where
        T: Ord,
    {
        // Group children by origin.
        let mut children: HashMap<Dot, Vec<Dot>> = HashMap::new();
        for (id, n) in self.nodes.iter() {
            let o = if n.origin.is_head() {
                Dot::HEAD
            } else {
                self.resolve(n.origin).unwrap_or(Dot::HEAD)
            };
            children.entry(o).or_default().push(*id);
        }
        for v in children.values_mut() {
            v.sort_by_key(|id| sib_key(&self.nodes[id].create));
        }

        let mut out = Vec::with_capacity(self.nodes.len());
        let mut stack: Vec<Dot> = children
            .get(&Dot::HEAD)
            .cloned()
            .unwrap_or_default();
        stack.reverse(); // pop() yields sibling order

        let mut visited: BTreeSet<Dot> = BTreeSet::new();
        while let Some(id) = stack.pop() {
            if !visited.insert(id) {
                panic!("rga: cycle detected at {id} — corrupted structure");
            }
            let n = &self.nodes[&id];
            if n.live() {
                if let Some(v) = &n.val {
                    out.push((id, v.clone()));
                }
            }
            let mut kids = children.get(&id).cloned().unwrap_or_default();
            kids.reverse();
            for k in kids {
                stack.push(k);
            }
        }
        out
    }

    pub fn len(&self) -> usize
    where
        T: Ord,
    {
        self.materialize().len()
    }

    pub fn is_empty(&self) -> bool
    where
        T: Ord,
    {
        self.len() == 0
    }

    /// Number of tombstones still retaining structure (anchors + pending).
    pub fn tombstone_count(&self) -> usize {
        self.nodes.values().filter(|n| !n.live()).count()
    }

    /// Structural validation used by torture tests: every origin resolves
    /// (directly or via aliases) or is HEAD, and traversal terminates.
    pub fn validate(&self) -> Result<(), String>
    where
        T: Ord,
    {
        for (id, n) in self.nodes.iter() {
            if n.origin.is_head() {
                continue;
            }
            if self.resolve(n.origin).is_none() {
                return Err(format!("node {id}: origin {} unresolved", n.origin));
            }
        }
        let _ = self.materialize(); // panics internally on cycles
        Ok(())
    }
}

impl<T: Clone + PartialEq + Ord + std::fmt::Debug> Merge for Rga<T> {
    fn merge(&mut self, other: &Self) {
        for (&id, on) in other.nodes.iter() {
            match self.nodes.get_mut(&id) {
                None => {
                    self.nodes.insert(id, on.clone());
                }
                Some(mine) => {
                    mine.tomb_dots.extend(on.tomb_dots.iter().copied());
                    mine.collected |= on.collected;
                    // Payload may transiently return from a lagging replica;
                    // harmless (element is dead) and re-dropped by next GC.
                    if mine.val.is_none() {
                        mine.val = on.val.clone();
                    }
                }
            }
        }
        for (&from, &to) in other.aliases.iter() {
            self.aliases.entry(from).or_insert(to);
        }
    }
}

impl<T: Clone + PartialEq + Ord + std::fmt::Debug> Replicated for Rga<T> {
    fn delta_since(&self, have: &VClock) -> Self {
        let mut out = Rga::new();
        for (&id, n) in self.nodes.iter() {
            let fresh_tombs: BTreeSet<Dot> =
                n.tomb_dots.iter().copied().filter(|d| !have.includes(*d)).collect();
            if !have.includes(id) {
                out.nodes.insert(id, n.clone());
            } else if !fresh_tombs.is_empty() {
                out.nodes.insert(
                    id,
                    RgaNode {
                        create: id,
                        origin: n.origin,
                        val: None,
                        tomb_dots: fresh_tombs,
                        collected: false,
                    },
                );
            }
        }
        out.aliases = self.aliases.clone();
        out
    }

    fn gc_stable(&mut self, frontier: &VClock) {
        // Phase 1: collect fully-stable tombstones (drop payload, mark dead).
        for n in self.nodes.values_mut() {
            if n.collected {
                continue;
            }
            let stable_removal = n.tomb_dots.iter().any(|rd| frontier.includes(*rd));
            if stable_removal {
                n.collected = true;
                n.val = None;
                n.tomb_dots.clear();
            }
        }
        // Phase 2: compact runs of collected siblings sharing a resolved
        // origin. Deterministic given (nodes, aliases), so replicas that run
        // compaction on equal state derive equal results.
        let mut children: HashMap<Dot, Vec<Dot>> = HashMap::new();
        for (id, n) in self.nodes.iter() {
            let o = if n.origin.is_head() {
                Dot::HEAD
            } else {
                self.resolve(n.origin).unwrap_or(Dot::HEAD)
            };
            children.entry(o).or_default().push(*id);
        }
        let mut runs: Vec<Vec<Dot>> = Vec::new();
        for (_, mut ids) in children.into_iter() {
            ids.sort_by_key(|id| sib_key(&self.nodes[id].create));
            let mut cur: Vec<Dot> = Vec::new();
            for id in ids {
                if self.nodes[&id].collected {
                    cur.push(id);
                } else if !cur.is_empty() {
                    runs.push(std::mem::take(&mut cur));
                }
            }
            if !cur.is_empty() {
                runs.push(cur);
            }
        }
        for run in runs {
            if run.len() < 2 {
                continue;
            }
            let rep = run[0];
            for &absorbed in &run[1..] {
                self.aliases.insert(absorbed, rep);
                self.nodes.remove(&absorbed);
            }
        }
    }

    fn meta_bytes(&self) -> usize {
        let nodes: usize = self
            .nodes
            .iter()
            .map(|(_, n)| 40 + std::mem::size_of::<T>() * usize::from(n.val.is_some()))
            .sum();
        8 + nodes + self.aliases.len() * 16
    }
}
