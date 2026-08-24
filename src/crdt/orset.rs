//! Observed-remove set (OR-set) with *explicit removal events*.
//!
//! Design notes — this is where tombstone GC soundness is won or lost:
//!
//! * An **add** allocates one fresh dot `d` and records `adds[k] ∋ d`.
//! * A **remove** observes all currently-live dots `{d1..dn}` of an element,
//!   allocates ONE fresh removal dot `rd`, and records
//!   `rems[k][rd] = {d1..dn}`. The removed dots are dropped from `adds`
//!   immediately (local application), mirroring what every other replica will
//!   compute when it applies the same event.
//! * `merge` unions both maps pointwise. An element is live iff it has some
//!   add-dot not covered by any recorded removal.
//!
//! Why removals get their own dots: a tombstone may be discarded only once we
//! can *prove* no replica can resurrect the deleted dots. That proof needs to
//! know that every replica has observed the removal itself. Version vectors
//! summarize per-actor event counters, so removals must be events (dots) to be
//! summarizable. `gc_stable` drops `rems[k][rd]` iff `frontier includes rd`.
//!
//! Soundness argument (see README §invariants I3):
//!   frontier ⊒ rd  ⟹  every replica durably observed the removal event,
//!   hence every replica has already moved the covered dots out of its live
//!   set. No future merge can contribute those dots as *live* anywhere, so
//!   the record is dead weight and safe to delete. A defensive strip of the
//!   covered dots from `adds` runs at collection time anyway.

use crate::clock::VClock;
use crate::crdt::{Merge, Replicated};
use crate::id::Dot;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ORSet<E: Ord + Clone> {
    /// element -> live (not yet removed) add-dots
    pub adds: BTreeMap<E, BTreeSet<Dot>>,
    /// element -> removal dot -> the add-dots that removal observed & killed
    pub rems: BTreeMap<E, BTreeMap<Dot, BTreeSet<Dot>>>,
}

impl<E: Ord + Clone> ORSet<E> {
    pub fn new() -> Self {
        ORSet {
            adds: BTreeMap::new(),
            rems: BTreeMap::new(),
        }
    }

    pub fn add(&mut self, d: Dot, elem: E) {
        self.adds.entry(elem).or_default().insert(d);
    }

    /// Dots currently making `elem` live.
    fn covered(&self, elem: &E) -> BTreeSet<Dot> {
        let mut out = BTreeSet::new();
        if let Some(rs) = self.rems.get(elem) {
            for s in rs.values() {
                out.extend(s.iter().copied());
            }
        }
        out
    }

    pub fn live_dots(&self, elem: &E) -> BTreeSet<Dot> {
        let mut live = self.adds.get(elem).cloned().unwrap_or_default();
        let cov = self.covered(elem);
        for d in cov {
            live.remove(&d);
        }
        live
    }

    /// Observed-remove: kills exactly the dots visible now. Returns true if
    /// anything was actually removed. Consumes one removal dot.
    pub fn remove(&mut self, rd: Dot, elem: &E) -> bool {
        let live = self.live_dots(elem);
        if live.is_empty() {
            return false;
        }
        // Local application mirrors remote application: move out of adds.
        if let Some(a) = self.adds.get_mut(elem) {
            for d in &live {
                a.remove(d);
            }
            if a.is_empty() {
                self.adds.remove(elem);
            }
        }
        self.rems
            .entry(elem.clone())
            .or_default()
            .insert(rd, live);
        true
    }

    pub fn contains(&self, elem: &E) -> bool {
        !self.live_dots(elem).is_empty()
    }

    /// Sorted list of live elements (deterministic across replicas).
    pub fn value(&self) -> Vec<E> {
        self.adds
            .keys()
            .filter(|k| !self.live_dots(k).is_empty())
            .cloned()
            .collect()
    }

    pub fn len(&self) -> usize {
        self.value().len()
    }

    pub fn is_empty(&self) -> bool {
        self.value().is_empty()
    }

    /// Number of retained removal records (tombstones) — the GC-able metadata.
    pub fn tombstone_count(&self) -> usize {
        self.rems.values().map(|m| m.len()).sum()
    }
}

impl<E: Ord + Clone + std::fmt::Debug> Merge for ORSet<E> {
    fn merge(&mut self, other: &Self) {
        for (k, oadds) in other.adds.iter() {
            self.adds.entry(k.clone()).or_default().extend(oadds.iter().copied());
        }
        for (k, orems) in other.rems.iter() {
            let mine = self.rems.entry(k.clone()).or_default();
            for (rd, cov) in orems.iter() {
                mine.entry(*rd).or_default().extend(cov.iter().copied());
            }
        }
    }
}

impl<E: Ord + Clone + std::fmt::Debug> Replicated for ORSet<E> {
    fn delta_since(&self, have: &VClock) -> Self {
        let mut out = ORSet::new();
        for (k, dots) in self.adds.iter() {
            let fresh: BTreeSet<Dot> =
                dots.iter().copied().filter(|d| !have.includes(*d)).collect();
            if !fresh.is_empty() {
                out.adds.insert(k.clone(), fresh);
            }
        }
        for (k, rs) in self.rems.iter() {
            let fresh: BTreeMap<Dot, BTreeSet<Dot>> = rs
                .iter()
                .filter(|(rd, _)| !have.includes(**rd))
                .map(|(rd, cov)| (*rd, cov.clone()))
                .collect();
            if !fresh.is_empty() {
                out.rems.insert(k.clone(), fresh);
            }
        }
        out
    }

    fn gc_stable(&mut self, frontier: &VClock) {
        let keys: Vec<E> = self.rems.keys().cloned().collect();
        for k in keys {
            let stable_rds: Vec<Dot> = self.rems[&k]
                .keys()
                .copied()
                .filter(|rd| frontier.includes(*rd))
                .collect();
            if stable_rds.is_empty() {
                continue;
            }
            let entry = self.rems.get_mut(&k).unwrap();
            for rd in stable_rds {
                // Defensive: also purge any covered dots that somehow ended up
                // back in `adds` (cannot happen under the ack discipline, but
                // stripping makes resurrection structurally impossible).
                let covered = entry.remove(&rd).unwrap_or_default();
                if let Some(a) = self.adds.get_mut(&k) {
                    for d in covered {
                        a.remove(&d);
                    }
                    if a.is_empty() {
                        self.adds.remove(&k);
                    }
                }
            }
            if entry.is_empty() {
                self.rems.remove(&k);
            }
        }
    }

    fn meta_bytes(&self) -> usize {
        let adds: usize = self
            .adds
            .iter()
            .map(|(_k, v)| std::mem::size_of::<E>() + v.len() * 12)
            .sum();
        let rems: usize = self
            .rems
            .iter()
            .map(|(_k, m)| {
                std::mem::size_of::<E>()
                    + m.iter().map(|(_, s)| 12 + s.len() * 12).sum::<usize>()
            })
            .sum();
        16 + adds + rems
    }
}
