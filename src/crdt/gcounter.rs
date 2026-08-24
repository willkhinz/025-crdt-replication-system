//! Grow-only counter.
//!
//! Implementation note: the textbook G-counter stores per-actor *counts* and
//! merges by pointwise max. That encoding silently assumes each component owns
//! a gap-free private counter sequence per actor. Under **composition** — our
//! framework's whole point — a single global dot allocator feeds many
//! components, so per-component sequences have gaps and `max(count)` would
//! drop events. We therefore store the grow-only *event set* (dots) directly;
//! merge is set union, which is correct under arbitrary composition. The
//! classic packing is an optimization layered on top of a private allocator,
//! not a semantic primitive.

use crate::clock::VClock;
use crate::crdt::{Merge, Replicated};
use crate::id::Dot;
use std::collections::BTreeSet;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GCounter {
    pub events: BTreeSet<Dot>,
}

impl GCounter {
    pub fn new() -> Self {
        GCounter {
            events: BTreeSet::new(),
        }
    }

    /// Record one increment event (its freshly allocated dot).
    pub fn apply(&mut self, d: Dot) {
        self.events.insert(d);
    }

    pub fn value(&self) -> u128 {
        self.events.len() as u128
    }
}

impl Merge for GCounter {
    fn merge(&mut self, other: &Self) {
        self.events.extend(other.events.iter().copied());
    }
}

impl Replicated for GCounter {
    /// Delta: only the events the receiver has not observed.
    fn delta_since(&self, have: &VClock) -> Self {
        GCounter {
            events: self
                .events
                .iter()
                .copied()
                .filter(|d| !have.includes(*d))
                .collect(),
        }
    }

    fn gc_stable(&mut self, _frontier: &VClock) {
        // Grow-only: no tombstones to collect.
    }

    fn meta_bytes(&self) -> usize {
        8 + self.events.len() * 12
    }
}
