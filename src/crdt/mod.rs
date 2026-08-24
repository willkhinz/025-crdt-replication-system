//! # Generic CRDT framework
//!
//! Every CRDT in this crate is a *state-based* CRDT whose `merge` is required
//! to form a join-semilattice operation:
//!
//! * **commutative**: `a.merge(b)` == `b.merge(a)`
//! * **associative**: `(a.merge(b)).merge(c)` == `a.merge(b.merge(c))`
//! * **idempotent**:  `a.merge(a)` == `a`
//!
//! These three laws are exactly what guarantees Strong Eventual Consistency:
//! gossip delivers states in arbitrary order, with duplicates, so merge must
//! behave like a lattice join. The property harness checks the laws directly,
//! on every CRDT including compositions.
//!
//! Composition: `Pair<A, B>` is the categorical product of two lattices —
//! pointwise merge preserves commutativity/associativity/idempotence
//! automatically. The PN-counter is implemented *as* `Pair<GCounter, GCounter>`
//! rather than hand-written, demonstrating that composition cannot break the
//! algebra when done this way. The nested document composes the same way at
//! larger scale (a registry of independently-merging nodes).

use crate::clock::VClock;
use std::fmt::Debug;

pub mod document;
pub mod gcounter;
pub mod lwwreg;
pub mod mvreg;
pub mod orset;
pub mod rga;

/// Join-semilattice merge. Implementations must satisfy the three lattice
/// laws above; the harness verifies them empirically for every type.
pub trait Merge: Clone + Debug {
    fn merge(&mut self, other: &Self);
}

/// Extra capabilities needed by the replication runtime beyond `Merge`.
///
/// `delta_since` must return a partial state that, when merged into a replica
/// whose knowledge is `have`, contributes exactly the events of `self` that
/// `have` lacks. The *context* shipped alongside any delta is always the
/// sender's full version vector (see `replica.rs`) — the receiver advances its
/// own vector to that context, because events already superseded inside the
/// sender (e.g. clobbered register writes) may legitimately not appear in the
/// delta body even though they are part of the sender's causal history.
pub trait Replicated: Merge {
    /// Partial state covering `self`'s events unknown to `have`.
    fn delta_since(&self, have: &VClock) -> Self;

    /// Drop tombstone metadata that has become causally stable.
    ///
    /// Soundness contract: `frontier` is the pointwise minimum over ALL live
    /// replicas' acknowledged version vectors (including our own). An event
    /// dominated by the frontier has been durably observed by every replica,
    /// so any tombstone recording only frontier-dominated events can never be
    /// needed again by anyone. Implementations must not drop anything else.
    fn gc_stable(&mut self, frontier: &VClock);

    /// Estimated metadata footprint in bytes (for growth measurements).
    fn meta_bytes(&self) -> usize;
}

/// Categorical product of two CRDTs: merges pointwise.
///
/// This is the framework's basic composition operator. Laws are inherited:
/// each component obeys them, hence the pair does. Nested deeper pairs give
/// arbitrarily wide products (the document CRDT generalizes this to dynamic
/// trees).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pair<A, B> {
    pub first: A,
    pub second: B,
}

impl<A, B> Pair<A, B> {
    pub fn of(first: A, second: B) -> Self {
        Pair { first, second }
    }
}

impl<A: Merge, B: Merge> Merge for Pair<A, B> {
    fn merge(&mut self, other: &Self) {
        self.first.merge(&other.first);
        self.second.merge(&other.second);
    }
}

impl<A: Replicated, B: Replicated> Replicated for Pair<A, B> {
    fn delta_since(&self, have: &VClock) -> Self {
        Pair::of(self.first.delta_since(have), self.second.delta_since(have))
    }
    fn gc_stable(&mut self, frontier: &VClock) {
        self.first.gc_stable(frontier);
        self.second.gc_stable(frontier);
    }
    fn meta_bytes(&self) -> usize {
        self.first.meta_bytes() + self.second.meta_bytes()
    }
}

/// A PN-counter, built purely by composition: positive votes in one
/// G-counter, negative votes in another. Value = P - N.
pub type PNCounter = Pair<gcounter::GCounter, gcounter::GCounter>;

impl PNCounter {
    pub fn new() -> Self {
        Pair::of(gcounter::GCounter::new(), gcounter::GCounter::new())
    }
    pub fn increment(&mut self, d: crate::id::Dot) {
        self.first.apply(d);
    }
    pub fn decrement(&mut self, d: crate::id::Dot) {
        self.second.apply(d);
    }
    pub fn value(&self) -> i128 {
        self.first.value() as i128 - self.second.value() as i128
    }
}

impl Default for PNCounter {
    fn default() -> Self {
        PNCounter::new()
    }
}

#[cfg(test)]
mod smoke_tests {
    use super::*;
    use crate::crdt::document::*;
    use crate::crdt::rga::Rga;
    use crate::crdt::gcounter::GCounter;
    use crate::crdt::orset::ORSet;
    use crate::id::{Actor, Dot};

    fn merge_both<A: Merge>(a: &mut A, b: &mut A) {
        let x = a.clone();
        a.merge(&b.clone());
        b.merge(&x);
    }

    #[test]
    fn gcounter_converges() {
        let mut a = GCounter::new();
        let mut b = GCounter::new();
        a.apply(crate::id::Dot { actor: 1, ctr: 1 });
        a.apply(crate::id::Dot { actor: 1, ctr: 2 });
        b.apply(crate::id::Dot { actor: 2, ctr: 1 });
        merge_both(&mut a, &mut b);
        assert_eq!(a.value(), 3);
        assert_eq!(a, b);
    }

    #[test]
    fn pncounter_composed() {
        use crate::id::Dot;
        let mut a = PNCounter::new();
        let mut b = PNCounter::new();
        a.increment(Dot { actor: 1, ctr: 1 });
        a.decrement(Dot { actor: 1, ctr: 2 });
        b.increment(Dot { actor: 2, ctr: 1 });
        merge_both(&mut a, &mut b);
        assert_eq!(a.value(), 1);
        assert_eq!(a, b);
    }

    #[test]
    fn orset_remove_then_merge() {
        let mut a: ORSet<String> = ORSet::new();
        let mut b: ORSet<String> = ORSet::new();
        let d1 = crate::id::Dot { actor: 1, ctr: 1 };
        a.add(d1, "x".into());
        merge_both(&mut a, &mut b);
        // both see x; a removes it
        let mut act = Actor::new(1);
        let rd = act.next_dot();
        assert!(a.remove(rd, &"x".into()));
        merge_both(&mut a, &mut b);
        assert!(!a.contains(&"x".into()));
        assert!(!b.contains(&"x".into()));
        // concurrent re-add wins over the old removal
        let d2 = crate::id::Dot { actor: 2, ctr: 5 };
        b.add(d2, "x".into());
        merge_both(&mut a, &mut b);
        assert!(a.contains(&"x".into()));
        assert_eq!(a, b);
    }

    #[test]
    fn rga_concurrent_insert_same_position() {
        let mut a: Rga<char> = Rga::new();
        let mut b: Rga<char> = Rga::new();
        let h = Dot::HEAD;
        let x = a.insert_after(Dot { actor: 1, ctr: 1 }, h, 'x');
        let y = b.insert_after(Dot { actor: 2, ctr: 1 }, h, 'y');
        // b also inserts after x's element without knowing it? No—concurrent:
        // insert after HEAD on both sides is the torture case.
        merge_both(&mut a, &mut b);
        let sa: String = a.materialize().into_iter().map(|(_, c)| c).collect();
        let sb: String = b.materialize().into_iter().map(|(_, c)| c).collect();
        assert_eq!(sa, sb);
        assert_eq!(sa.len(), 2);
        let _ = (x, y);
        a.validate().unwrap();
    }

    #[test]
    fn rga_insert_after_deleted_anchor() {
        let mut a: Rga<char> = Rga::new();
        let mut b: Rga<char> = Rga::new();
        let h = Dot::HEAD;
        let n1 = a.insert_after(Dot { actor: 1, ctr: 1 }, h, 'A');
        merge_both(&mut a, &mut b);
        // concurrent: a deletes A, b inserts B after A
        let _ = a.delete(n1, Dot { actor: 1, ctr: 9 });
        let _ = b.insert_after(Dot { actor: 2, ctr: 7 }, n1, 'B');
        merge_both(&mut a, &mut b);
        let sa: String = a.materialize().into_iter().map(|(_, c)| c).collect();
        let sb: String = b.materialize().into_iter().map(|(_, c)| c).collect();
        assert_eq!(sa, sb);
        assert_eq!(sa, "B"); // B survives, anchored where A used to be
        a.validate().unwrap();
    }

    #[test]
    fn document_nested_ops() {
        let mut a = Document::new();
        let mut act = Actor::new(1);
        let setop = OpBuilder::new(&mut act).map_set(ROOT, "counter", ChildKind::Counter);
        let cid = match &setop {
            DocOp::MapSet { child_id, .. } => *child_id,
            _ => unreachable!(),
        };
        a.apply(&setop);
        let inc = DocOp::CounterAdd { node: cid, positive: true, d: act.next_dot() };
        a.apply(&inc);
        assert_eq!(a.value(), DocValue::Map(
            [("counter".to_string(), DocValue::Counter(1))].into_iter().collect()
        ));
        // replicate into fresh doc
        let mut b = Document::default();
        b.merge(&a);
        assert_eq!(a.value(), b.value());

        // register siblings
        let reg_set = OpBuilder::new(&mut act).map_set(ROOT, "r", ChildKind::Map);
        let _ = reg_set;
    }
}
