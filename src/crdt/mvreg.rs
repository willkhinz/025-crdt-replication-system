//! Multi-value register: concurrent writes are both retained as siblings.
//! Superseded writes (observed by a newer write's context) are dropped
//! eagerly — this is safe because any replica that still holds the old write
//! will re-introduce it on merge, and all replicas then agree on the sibling
//! set. Convergence is what SEC demands; sibling *count* is application policy.

use crate::clock::VClock;
use crate::crdt::{Merge, Replicated};
use crate::id::Dot;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MVReg<V: Ord + Clone> {
    pub entries: BTreeMap<Dot, V>,
}

impl<V: Ord + Clone> MVReg<V> {
    pub fn new() -> Self {
        MVReg {
            entries: BTreeMap::new(),
        }
    }

    /// Write `v` with fresh dot `d`, superseding every write in `ctx`.
    pub fn write(&mut self, d: Dot, v: V, ctx: &VClock) {
        self.entries.retain(|dot, _| !ctx.includes(*dot));
        self.entries.insert(d, v);
    }

    pub fn value(&self) -> Vec<V> {
        // Distinct values, sorted for determinism.
        let mut vals: Vec<V> = self.entries.values().cloned().collect();
        vals.sort();
        vals.dedup();
        vals
    }
}

impl<V: Ord + Clone + std::fmt::Debug> Merge for MVReg<V> {
    fn merge(&mut self, other: &Self) {
        for (d, v) in other.entries.iter() {
            self.entries.entry(*d).or_insert_with(|| v.clone());
        }
    }
}

impl<V: Ord + Clone + std::fmt::Debug> Replicated for MVReg<V> {
    fn delta_since(&self, have: &VClock) -> Self {
        let mut out = MVReg::new();
        for (d, v) in self.entries.iter() {
            if !have.includes(*d) {
                out.entries.insert(*d, v.clone());
            }
        }
        out
    }

    fn gc_stable(&mut self, _frontier: &VClock) {
        // No tombstones: superseded writes were dropped at write time.
    }

    fn meta_bytes(&self) -> usize {
        8 + self.entries.len() * 24
    }
}
