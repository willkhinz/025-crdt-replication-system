//! Nested JSON-document-like CRDT: a dynamic tree composing the other CRDTs.
//!
//! Structure: a registry of nodes (`Dot`-identified) plus a distinguished
//! root map. Bodies:
//!
//! * **Map** — string keys → child node bindings, using an OR-set of
//!   `(key, child)` pairs. Setting a key concurrently from two replicas
//!   yields two live bindings; the exposed value is the one added by the
//!   greatest dot (deterministic, convergent "latest-add-wins" display;
//!   both children remain addressable until explicitly deleted). Deleting a
//!   key is observed-remove, so a concurrent re-set wins (add-wins).
//! * **List** — an [`Rga`] of child node ids: ordered collections with the
//!   sequence CRDT's concurrency guarantees.
//! * **Reg** — an [`MVReg`] of leaf values: concurrent writes surface as
//!   siblings (application policy resolves them downstream).
//! * **Counter** — a PN-counter leaf.
//!
//! Every node merges independently; the document merge unions registries and
//! delegates per-body. This is composition at scale: because each body obeys
//! the lattice laws and the registry union does too, the whole document does.
//!
//! ## What is *not* collected (see README §limits)
//!
//! Internal tombstones (map bindings, list elements, register history) are
//! garbage-collected on causal stability exactly like the standalone types.
//! However, **node bodies themselves are never structurally removed**, even
//! when their subtree becomes unreachable: a concurrently-created operation
//! may still address the node, and — as with RGA anchors (invariant I5) —
//! dropping the body would make such late operations dangling. Empty shells
//! cost O(1); their *contents* shrink to zero via internal GC.

use crate::clock::VClock;
use crate::crdt::mvreg::MVReg;
use crate::crdt::orset::ORSet;
use crate::crdt::rga::Rga;
use crate::crdt::{Merge, PNCounter, Replicated};
use crate::id::{Actor, Dot};
use std::collections::BTreeMap;
use std::fmt;

/// Leaf primitive stored in registers.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => write!(f, "null"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Int(i) => write!(f, "{i}"),
            Value::Str(s) => write!(f, "{s:?}"),
        }
    }
}

pub type NodeId = Dot;

/// Root sentinel: actor `u16::MAX` is reserved and never used by replicas.
pub const ROOT: NodeId = Dot {
    actor: u16::MAX,
    ctr: 0,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeBody {
    Map(ORSet<(String, NodeId)>),
    List(Rga<NodeId>),
    Reg(MVReg<Value>),
    Counter(PNCounter),
}

impl NodeBody {
    fn merge_body(&mut self, other: &NodeBody) {
        match (self, other) {
            (NodeBody::Map(a), NodeBody::Map(b)) => a.merge(b),
            (NodeBody::List(a), NodeBody::List(b)) => a.merge(b),
            (NodeBody::Reg(a), NodeBody::Reg(b)) => a.merge(b),
            (NodeBody::Counter(a), NodeBody::Counter(b)) => a.merge(b),
            _ => panic!("document: node type mismatch — corrupted addressing"),
        }
    }

    fn meta_bytes(&self) -> usize {
        match self {
            NodeBody::Map(m) => m.meta_bytes(),
            NodeBody::List(l) => l.meta_bytes(),
            NodeBody::Reg(r) => r.meta_bytes(),
            NodeBody::Counter(c) => c.meta_bytes(),
        }
    }

    /// Live (reachable-through-bindings) children of a map/list node.
    fn live_children(&self) -> Vec<NodeId> {
        match self {
            NodeBody::Map(m) => {
                let mut live = Vec::new();
                for ((k, n), _) in m.adds.iter() {
                    if !m.live_dots(&(k.clone(), *n)).is_empty() {
                        live.push(*n);
                    }
                }
                live
            }
            NodeBody::List(l) => l.materialize().into_iter().map(|(d, _)| d).collect(),
            _ => Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChildKind {
    Map,
    List,
    Counter,
    Reg,
}

/// Self-contained operation (all dots baked at generation time so ops can be
/// transported verbatim through the causal broadcast layer).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocOp {
    MapSet {
        map: NodeId,
        key: String,
        bind: Dot,
        child_id: Dot,
        kind: ChildKind,
    },
    MapDeleteKey {
        map: NodeId,
        key: String,
        rd: Dot,
    },
    ListInsert {
        list: NodeId,
        origin: Dot,
        elem_id: Dot,
    },
    ListDelete {
        list: NodeId,
        elem: Dot,
        rd: Dot,
    },
    CounterAdd {
        node: NodeId,
        positive: bool,
        d: Dot,
    },
    RegWrite {
        node: NodeId,
        v: Value,
        d: Dot,
        /// Sender's version vector at send time: which prior register writes
        /// this write supersedes.
        ctx: VClock,
    },
}

impl DocOp {
    /// Dots consumed by applying this op (deterministic).
    pub fn dots(&self) -> Vec<Dot> {
        match self {
            DocOp::MapSet { bind, child_id, .. } => vec![*bind, *child_id],
            DocOp::MapDeleteKey { rd, .. } => vec![*rd],
            DocOp::ListInsert { elem_id, .. } => vec![*elem_id],
            DocOp::ListDelete { rd, .. } => vec![*rd],
            DocOp::CounterAdd { d, .. } => vec![*d],
            DocOp::RegWrite { d, .. } => vec![*d],
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Document {
    pub nodes: BTreeMap<NodeId, NodeBody>,
}

/// Materialized observable document (deep structural equality target).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocValue {
    Leaf(Value),
    Siblings(Vec<Value>),
    Map(BTreeMap<String, DocValue>),
    List(Vec<DocValue>),
    Counter(i128),
}

impl Document {
    pub fn new() -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(ROOT, NodeBody::Map(ORSet::new()));
        Document { nodes }
    }

    pub fn ensure_root(&mut self) {
        self.nodes.entry(ROOT).or_insert_with(|| NodeBody::Map(ORSet::new()));
    }

    /// Allocate a fresh child node body of `kind` under id `d`.
    fn alloc_child(kind: ChildKind) -> NodeBody {
        match kind {
            ChildKind::Map => NodeBody::Map(ORSet::new()),
            ChildKind::List => NodeBody::List(Rga::new()),
            ChildKind::Counter => NodeBody::Counter(PNCounter::new()),
            ChildKind::Reg => NodeBody::Reg(MVReg::new()),
        }
    }

    /// Apply a fully-dotted op locally. `local_vv` is the applying replica's
    /// current knowledge (used by RegWrite supersede when the op carries none
    /// — see `apply_with_ctx`).
    pub fn apply(&mut self, op: &DocOp) {
        match op {
            DocOp::MapSet {
                map,
                key,
                bind,
                child_id,
                kind,
            } => {
                self.nodes
                    .entry(*child_id)
                    .or_insert_with(|| Self::alloc_child(*kind));
                if let Some(NodeBody::Map(m)) = self.nodes.get_mut(map) {
                    m.add(*bind, (key.clone(), *child_id));
                }
            }
            DocOp::MapDeleteKey { map, key, rd } => {
                if let Some(NodeBody::Map(m)) = self.nodes.get_mut(map) {
                    let victims: Vec<(String, NodeId)> = m
                        .adds
                        .keys()
                        .filter(|(k, _)| k == key)
                        .cloned()
                        .collect();
                    for v in victims {
                        m.remove(*rd, &v);
                    }
                }
            }
            DocOp::ListInsert {
                list,
                origin,
                elem_id,
            } => {
                self.nodes.entry(*elem_id).or_insert_with(|| {
                    NodeBody::List(Rga::new())
                });
                if let Some(NodeBody::List(l)) = self.nodes.get_mut(list) {
                    l.insert_after(*elem_id, *origin, *elem_id);
                }
            }
            DocOp::ListDelete { list, elem, rd } => {
                if let Some(NodeBody::List(l)) = self.nodes.get_mut(list) {
                    l.delete(*elem, *rd);
                }
            }
            DocOp::CounterAdd {
                node,
                positive,
                d,
            } => {
                self.nodes.entry(*node).or_insert_with(|| {
                    NodeBody::Counter(PNCounter::new())
                });
                if let Some(NodeBody::Counter(c)) = self.nodes.get_mut(node) {
                    if *positive {
                        c.increment(*d)
                    } else {
                        c.decrement(*d)
                    }
                }
            }
            DocOp::RegWrite { node, v, d, ctx } => {
                self.nodes.entry(*node).or_insert_with(|| NodeBody::Reg(MVReg::new()));
                if let Some(NodeBody::Reg(r)) = self.nodes.get_mut(node) {
                    r.write(*d, v.clone(), ctx);
                }
            }
        }
    }

    /// Materialized value.
    pub fn value(&self) -> DocValue {
        self.node_value(&ROOT)
    }

    fn node_value(&self, id: &NodeId) -> DocValue {
        match self.nodes.get(id) {
            Some(NodeBody::Map(m)) => {
                let mut out: BTreeMap<String, (Dot, NodeId)> = BTreeMap::new();
                for ((k, n), _dots) in m.adds.iter() {
                    let live = m.live_dots(&(k.clone(), *n));
                    if live.is_empty() {
                        continue;
                    }
                    let best = *live.iter().max().unwrap();
                    let e = out.entry(k.clone()).or_insert((best, *n));
                    if best > e.0 {
                        *e = (best, *n);
                    }
                }
                DocValue::Map(
                    out.into_iter()
                        .map(|(k, (_, n))| (k, self.node_value(&n)))
                        .collect(),
                )
            }
            Some(NodeBody::List(l)) => DocValue::List(
                l.materialize()
                    .into_iter()
                    .map(|(_, n)| self.node_value(&n))
                    .collect(),
            ),
            Some(NodeBody::Reg(r)) => {
                let sibs = r.value();
                if sibs.len() == 1 {
                    DocValue::Leaf(sibs[0].clone())
                } else {
                    DocValue::Siblings(sibs)
                }
            }
            Some(NodeBody::Counter(c)) => DocValue::Counter(c.value()),
            None => DocValue::Leaf(Value::Null),
        }
    }

    // ---- convenience accessors used by generators/tests ------------------

    pub fn body(&self, id: &NodeId) -> Option<&NodeBody> {
        self.nodes.get(id)
    }

    /// All node ids currently present (for generators picking op targets).
    pub fn node_ids(&self) -> Vec<NodeId> {
        self.nodes.keys().copied().collect()
    }

    pub fn map_keys(&self, id: &NodeId) -> Vec<String> {
        match self.nodes.get(id) {
            Some(NodeBody::Map(m)) => {
                // adds is sorted by (key, node); keys come out contiguous.
                let mut ks: Vec<String> = Vec::new();
                for ((k, _), _) in m.adds.iter() {
                    if ks.last().map(|last| last != k).unwrap_or(true) {
                        ks.push(k.clone());
                    }
                }
                ks
            }
            _ => Vec::new(),
        }
    }

    pub fn map_targets(&self, id: &NodeId, key: &str) -> Vec<NodeId> {
        match self.nodes.get(id) {
            Some(NodeBody::Map(m)) => {
                let mut ts: Vec<NodeId> = Vec::new();
                for ((k, n), _) in m.adds.iter() {
                    if k == key && m.contains(&(k.clone(), *n)) {
                        ts.push(*n);
                    }
                }
                ts.sort();
                ts.dedup();
                ts
            }
            _ => Vec::new(),
        }
    }

    pub fn list_elems(&self, id: &NodeId) -> Vec<Dot> {
        match self.nodes.get(id) {
            Some(NodeBody::List(l)) => l.materialize().into_iter().map(|(d, _)| d).collect(),
            _ => Vec::new(),
        }
    }

    pub fn tombstone_count(&self) -> usize {
        self.nodes
            .values()
            .map(|b| match b {
                NodeBody::Map(m) => m.tombstone_count(),
                NodeBody::List(l) => l.tombstone_count(),
                _ => 0,
            })
            .sum()
    }

    /// All node ids reachable from the root through live bindings
    /// (used by generators to pick operation targets).
    pub fn reachable_nodes(&self) -> Vec<NodeId> {
        let mut out = vec![ROOT];
        let mut i = 0;
        while i < out.len() {
            let id = out[i];
            i += 1;
            if let Some(body) = self.nodes.get(&id) {
                for c in body.live_children() {
                    if !out.contains(&c) {
                        out.push(c);
                    }
                }
            }
        }
        out
    }
}

impl Merge for Document {
    fn merge(&mut self, other: &Self) {
        for (&id, ob) in other.nodes.iter() {
            match self.nodes.get_mut(&id) {
                None => {
                    self.nodes.insert(id, ob.clone());
                }
                Some(mine) => mine.merge_body(ob),
            }
        }
    }
}

impl Replicated for Document {
    fn delta_since(&self, have: &VClock) -> Self {
        let mut out = Document::default();
        for (&id, body) in self.nodes.iter() {
            if !have.includes(id) {
                out.nodes.insert(id, body.clone());
                continue;
            }
            let partial = match body {
                NodeBody::Map(m) => NodeBody::Map(m.delta_since(have)),
                NodeBody::List(l) => NodeBody::List(l.delta_since(have)),
                NodeBody::Reg(r) => NodeBody::Reg(r.delta_since(have)),
                NodeBody::Counter(c) => NodeBody::Counter(c.delta_since(have)),
            };
            // Only include partial bodies that actually carry something.
            let nonempty = match &partial {
                NodeBody::Map(m) => !m.adds.is_empty() || !m.rems.is_empty(),
                NodeBody::List(l) => !l.nodes.is_empty(),
                NodeBody::Reg(r) => !r.entries.is_empty(),
                NodeBody::Counter(c) => {
                    !(c.first.events.is_empty() && c.second.events.is_empty())
                }
            };
            if nonempty {
                out.nodes.insert(id, partial);
            }
        }
        out
    }

    fn gc_stable(&mut self, frontier: &VClock) {
        for body in self.nodes.values_mut() {
            match body {
                NodeBody::Map(m) => m.gc_stable(frontier),
                NodeBody::List(l) => l.gc_stable(frontier),
                NodeBody::Reg(r) => r.gc_stable(frontier),
                NodeBody::Counter(c) => c.gc_stable(frontier),
            }
        }
    }

    fn meta_bytes(&self) -> usize {
        16 + self.nodes.iter().map(|(id, b)| 8 + b.meta_bytes() + std::mem::size_of_val(id)).sum::<usize>()
    }
}

/// Helper for building ops with freshly allocated dots.
pub struct OpBuilder<'a> {
    pub actor: &'a mut Actor,
}

impl<'a> OpBuilder<'a> {
    pub fn new(actor: &'a mut Actor) -> Self {
        OpBuilder { actor }
    }

    pub fn map_set(&mut self, map: NodeId, key: &str, kind: ChildKind) -> DocOp {
        let bind = self.actor.next_dot();
        let child_id = self.actor.next_dot();
        DocOp::MapSet {
            map,
            key: key.to_string(),
            bind,
            child_id,
            kind,
        }
    }

    pub fn map_delete_key(&mut self, map: NodeId, key: &str) -> DocOp {
        DocOp::MapDeleteKey {
            map,
            key: key.to_string(),
            rd: self.actor.next_dot(),
        }
    }

    pub fn list_insert(&mut self, list: NodeId, origin: Dot) -> DocOp {
        DocOp::ListInsert {
            list,
            origin,
            elem_id: self.actor.next_dot(),
        }
    }

    pub fn list_delete(&mut self, list: NodeId, elem: Dot) -> DocOp {
        DocOp::ListDelete {
            list,
            elem,
            rd: self.actor.next_dot(),
        }
    }

    pub fn counter_add(&mut self, node: NodeId, positive: bool) -> DocOp {
        DocOp::CounterAdd {
            node,
            positive,
            d: self.actor.next_dot(),
        }
    }

    pub fn reg_write(&mut self, node: NodeId, v: Value, ctx: &VClock) -> DocOp {
        DocOp::RegWrite {
            node,
            v,
            d: self.actor.next_dot(),
            ctx: ctx.clone(),
        }
    }
}
