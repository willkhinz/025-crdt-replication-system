//! Last-writer-wins register over a hybrid logical clock.
//!
//! Policy register: concurrent writes are resolved by a deterministic total
//! order (HLC, ties broken by actor id). This *deliberately discards* the
//! losing concurrent value — that is the semantics chosen, not an accident;
//! see README §limits. Convergence is trivially guaranteed because the order
//! is total and merge keeps the maximum.

use crate::crdt::{Merge, Replicated};
use crate::clock::VClock;
use crate::id::Hlc;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LwwReg<V: Clone> {
    pub slot: Option<(Hlc, V)>,
}

impl<V: Clone> LwwReg<V> {
    pub fn new() -> Self {
        LwwReg { slot: None }
    }

    pub fn write(&mut self, ts: Hlc, v: V) {
        match &self.slot {
            Some((cur, _)) if *cur >= ts => {}
            _ => self.slot = Some((ts, v)),
        }
    }

    pub fn value(&self) -> Option<&V> {
        self.slot.as_ref().map(|(_, v)| v)
    }
}

impl<V: Clone + std::fmt::Debug> Merge for LwwReg<V> {
    fn merge(&mut self, other: &Self) {
        let replace = match (&self.slot, &other.slot) {
            (_, None) => false,
            (None, Some(_)) => true,
            (Some((a, _)), Some((b, _))) => b > a,
        };
        if replace {
            self.slot = other.slot.clone();
        }
    }
}

impl<V: Clone + std::fmt::Debug> Replicated for LwwReg<V> {
    /// The whole state is one slot; ship it unless the receiver already has
    /// this exact timestamp.
    fn delta_since(&self, have: &VClock) -> Self {
        // HLCs are not dots; approximate "already have" by checking whether
        // the receiver's vector covers anything at all from our actor at a
        // counter >= ours is meaningless — instead we always ship the single
        // slot. It is O(1); equivalence is unaffected.
        let _ = have;
        self.clone()
    }

    fn gc_stable(&mut self, _frontier: &VClock) {}

    fn meta_bytes(&self) -> usize {
        8 + std::mem::size_of::<V>() + 16
    }
}
