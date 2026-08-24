//! Version vectors: compact causal-knowledge summaries.
//!
//! A `VClock` maps actor -> highest contiguous counter observed from that
//! actor. `v includes d` means "the event identified by dot d has been
//! observed". Version vectors are the backbone of:
//!   * delta computation (`delta_since`),
//!   * causal delivery (an op is deliverable when its context is included),
//!   * causal stability / GC (frontier = pointwise min over all acked vvs).

use crate::id::{Dot, ReplicaId};
use std::collections::BTreeMap;
use std::fmt;

#[derive(Clone, PartialEq, Eq, Default, Debug)]
pub struct VClock(pub BTreeMap<ReplicaId, u64>);

impl fmt::Display for VClock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[")?;
        for (i, (a, c)) in self.0.iter().enumerate() {
            if i > 0 {
                write!(f, ",")?;
            }
            write!(f, "{a}:{c}")?;
        }
        write!(f, "]")
    }
}

impl VClock {
    pub fn new() -> Self {
        VClock(BTreeMap::new())
    }

    pub fn from_dot(d: Dot) -> Self {
        let mut v = VClock::new();
        v.observe(d);
        v
    }

    pub fn get(&self, actor: ReplicaId) -> u64 {
        self.0.get(&actor).copied().unwrap_or(0)
    }

    pub fn observe(&mut self, d: Dot) {
        let e = self.0.entry(d.actor).or_insert(0);
        *e = (*e).max(d.ctr);
    }

    /// Pointwise max merge.
    pub fn merge(&mut self, other: &VClock) {
        for (&a, &c) in other.0.iter() {
            let e = self.0.entry(a).or_insert(0);
            *e = (*e).max(c);
        }
    }

    pub fn includes(&self, d: Dot) -> bool {
        self.get(d.actor) >= d.ctr
    }

    /// Does every event in `other` also appear in `self`?  (`other ⊑ self`)
    pub fn dominates(&self, other: &VClock) -> bool {
        other.0.iter().all(|(&a, &c)| self.get(a) >= c)
    }

    pub fn concurrent_with(&self, other: &VClock) -> bool {
        !self.dominates(other) && !other.dominates(self)
    }

    /// Events in `self` but not in `other`, expressed as intervals per actor.
    /// Used to compute the dots a delta must carry.
    pub fn minus(&self, other: &VClock) -> Vec<(ReplicaId, u64, u64)> {
        // inclusive ranges [lo, hi]
        let mut out = Vec::new();
        for (&a, &c) in self.0.iter() {
            let base = other.get(a);
            if c > base {
                out.push((a, base + 1, c));
            }
        }
        out
    }

    /// Total number of distinct events summarized (sum of counters).
    pub fn len(&self) -> u64 {
        self.0.values().sum()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Approximate serialized size in bytes (metadata accounting).
    pub fn byte_cost(&self) -> usize {
        2 + self.0.len() * 10 // actor id + varint-ish counter estimate
    }
}
