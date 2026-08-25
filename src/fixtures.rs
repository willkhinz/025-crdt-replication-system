//! Fixtures: one per CRDT under test. A fixture teaches the harness how to
//! generate random local operations, apply them, extract dots, and observe
//! the CRDT's *value* (the thing that must converge). The property harness is
//! generic over `Fixture`, so any new CRDT plugged in gets the full battery:
//! merge-law checks, SEC scenarios, causal delivery, GC soundness and
//! delta-vs-full equivalence — for free.

use crate::clock::VClock;
use crate::crdt::document::{ChildKind, DocOp, DocValue, Document, OpBuilder, Value as JValue, ROOT};
use crate::crdt::gcounter::GCounter;
use crate::crdt::lwwreg::LwwReg;
use crate::crdt::mvreg::MVReg;
use crate::crdt::orset::ORSet;
use crate::crdt::rga::Rga;
use crate::crdt::PNCounter;
use crate::id::{Actor, Dot, Hlc};
use crate::rng::Rng;

pub trait Fixture: 'static {
    const NAME: &'static str;
    type State: crate::crdt::Replicated + Default + Clone + PartialEq + std::fmt::Debug;
    type Op: Clone + std::fmt::Debug;
    type Value: PartialEq + std::fmt::Debug;

    /// Generate a random operation against current state.
    fn gen_op(rng: &mut Rng, st: &Self::State, actor: &mut Actor, vv: &VClock)
        -> Option<Self::Op>;
    fn apply(st: &mut Self::State, op: &Self::Op);
    fn dots(op: &Self::Op) -> Vec<Dot>;
    fn value(st: &Self::State) -> Self::Value;
}

// ---------------------------------------------------------------- g-counter

#[derive(Clone, Debug)]
pub enum GOp {
    Inc(Dot),
}

pub struct GCounterF;
impl Fixture for GCounterF {
    const NAME: &'static str = "gcounter";
    type State = GCounter;
    type Op = GOp;
    type Value = u128;

    fn gen_op(rng: &mut Rng, _st: &GCounter, actor: &mut Actor, _vv: &VClock) -> Option<GOp> {
        Some(GOp::Inc(actor.next_dot()))
    }
    fn apply(st: &mut GCounter, op: &GOp) {
        match op {
            GOp::Inc(d) => st.apply(*d),
        }
    }
    fn dots(op: &GOp) -> Vec<Dot> {
        match op {
            GOp::Inc(d) => vec![*d],
        }
    }
    fn value(st: &GCounter) -> u128 {
        st.value()
    }
}

// ---------------------------------------------------------------- pn-counter

#[derive(Clone, Debug)]
pub enum PNOp {
    Add { positive: bool, d: Dot },
}

pub struct PNCounterF;
impl Fixture for PNCounterF {
    const NAME: &'static str = "pncounter";
    type State = PNCounter;
    type Op = PNOp;
    type Value = i128;

    fn gen_op(rng: &mut Rng, _st: &PNCounter, actor: &mut Actor, _vv: &VClock) -> Option<PNOp> {
        Some(PNOp::Add {
            positive: rng.chance(3, 4),
            d: actor.next_dot(),
        })
    }
    fn apply(st: &mut PNCounter, op: &PNOp) {
        match op {
            PNOp::Add { positive, d } => {
                if *positive {
                    st.increment(*d)
                } else {
                    st.decrement(*d)
                }
            }
        }
    }
    fn dots(op: &PNOp) -> Vec<Dot> {
        match op {
            PNOp::Add { d, .. } => vec![*d],
        }
    }
    fn value(st: &PNCounter) -> i128 {
        st.value()
    }
}

// -------------------------------------------------------------------- or-set

pub const OR_UNIVERSE: usize = 24;

#[derive(Clone, Debug)]
pub enum OrOp {
    Add { elem: usize, d: Dot },
    Rem { elem: usize, rd: Dot },
}

pub type OrSetVal = Vec<usize>;

pub struct ORSetF;
impl Fixture for ORSetF {
    const NAME: &'static str = "orset";
    type State = ORSet<usize>;
    type Op = OrOp;
    type Value = OrSetVal;

    fn gen_op(rng: &mut Rng, st: &ORSet<usize>, actor: &mut Actor, _vv: &VClock) -> Option<OrOp> {
        let elem = rng.below(OR_UNIVERSE as u64) as usize;
        // Bias toward adds so the set stays interesting; removes need members.
        let live = !st.live_dots(&elem).is_empty();
        if live && rng.chance(2, 5) {
            Some(OrOp::Rem {
                elem,
                rd: actor.next_dot(),
            })
        } else {
            Some(OrOp::Add {
                elem,
                d: actor.next_dot(),
            })
        }
    }
    fn apply(st: &mut ORSet<usize>, op: &OrOp) {
        match op {
            OrOp::Add { elem, d } => st.add(*d, *elem),
            OrOp::Rem { elem, rd } => {
                st.remove(*rd, elem);
            }
        }
    }
    fn dots(op: &OrOp) -> Vec<Dot> {
        match op {
            OrOp::Add { d, .. } | OrOp::Rem { rd: d, .. } => vec![*d],
        }
    }
    fn value(st: &ORSet<usize>) -> OrSetVal {
        st.value()
    }
}

// --------------------------------------------------------------- mv-register

#[derive(Clone, Debug)]
pub struct MVWrite {
    pub v: i64,
    pub d: Dot,
    pub ctx: VClock,
}

pub struct MVRegF;
impl Fixture for MVRegF {
    const NAME: &'static str = "mvreg";
    type State = MVReg<i64>;
    type Op = MVWrite;
    type Value = Vec<i64>;

    fn gen_op(rng: &mut Rng, _st: &MVReg<i64>, actor: &mut Actor, vv: &VClock) -> Option<MVWrite> {
        Some(MVWrite {
            v: (rng.below(1000) as i64),
            d: actor.next_dot(),
            ctx: vv.clone(),
        })
    }
    fn apply(st: &mut MVReg<i64>, op: &MVWrite) {
        st.write(op.d, op.v, &op.ctx);
    }
    fn dots(op: &MVWrite) -> Vec<Dot> {
        vec![op.d]
    }
    fn value(st: &MVReg<i64>) -> Vec<i64> {
        st.value()
    }
}

// --------------------------------------------------------------- lww-register

#[derive(Clone, Debug)]
pub struct LwwWrite {
    pub ts: Hlc,
    pub v: i64,
    /// Causality bookkeeping dot (the register orders by HLC; the replication
    /// runtime tracks the dot).
    pub d: Dot,
}

pub struct LwwState {
    pub reg: LwwReg<i64>,
    pub hlc_last_millis: u64,
}
impl Default for LwwState {
    fn default() -> Self {
        LwwState {
            reg: LwwReg::new(),
            hlc_last_millis: 0,
        }
    }
}
impl Clone for LwwState {
    fn clone(&self) -> Self {
        LwwState {
            reg: self.reg.clone(),
            hlc_last_millis: self.hlc_last_millis,
        }
    }
}
impl PartialEq for LwwState {
    fn eq(&self, other: &Self) -> bool {
        self.reg == other.reg
    }
}
impl std::fmt::Debug for LwwState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.reg.fmt(f)
    }
}
impl crate::crdt::Merge for LwwState {
    fn merge(&mut self, other: &Self) {
        self.reg.merge(&other.reg);
    }
}
impl crate::crdt::Replicated for LwwState {
    fn delta_since(&self, have: &VClock) -> Self {
        LwwState {
            reg: self.reg.delta_since(have),
            hlc_last_millis: self.hlc_last_millis,
        }
    }
    fn gc_stable(&mut self, f: &VClock) {
        self.reg.gc_stable(f)
    }
    fn meta_bytes(&self) -> usize {
        self.reg.meta_bytes()
    }
}

pub struct LwwFixture;
impl Fixture for LwwFixture {
    const NAME: &'static str = "lwwreg";
    type State = LwwState;
    type Op = LwwWrite;
    type Value = Option<i64>;

    fn gen_op(rng: &mut Rng, st: &LwwState, actor: &mut Actor, _vv: &VClock) -> Option<LwwWrite> {
        let millis = st.hlc_last_millis + 1 + rng.below(3);
        let ts = Hlc {
            millis,
            ctr: 0,
            actor: actor.id,
        };
        Some(LwwWrite {
            ts,
            v: rng.below(1000) as i64,
            d: actor.next_dot(),
        })
    }
    fn apply(st: &mut LwwState, op: &LwwWrite) {
        st.hlc_last_millis = st.hlc_last_millis.max(op.ts.millis);
        st.reg.write(op.ts, op.v);
    }
    fn dots(op: &LwwWrite) -> Vec<Dot> {
        vec![op.d]
    }
    fn value(st: &LwwState) -> Option<i64> {
        st.reg.value().copied()
    }
}

// ----------------------------------------------------------------------- rga

#[derive(Clone, Debug)]
pub enum RgaOp {
    Insert { origin: Dot, id: Dot, ch: char },
    Delete { id: Dot, rd: Dot },
}

pub struct RgaF;
impl Fixture for RgaF {
    const NAME: &'static str = "rga";
    type State = Rga<char>;
    type Op = RgaOp;
    type Value = String;

    fn gen_op(rng: &mut Rng, st: &Rga<char>, actor: &mut Actor, _vv: &VClock) -> Option<RgaOp> {
        let elems = st.materialize();
        let do_delete = !elems.is_empty() && rng.chance(3, 10);
        if do_delete {
            let idx = rng.below(elems.len() as u64) as usize;
            let (id, _) = elems[idx];
            Some(RgaOp::Delete {
                id,
                rd: actor.next_dot(),
            })
        } else {
            // insert after HEAD or after a random live element
            let origin = if elems.is_empty() || rng.chance(1, 8) {
                Dot::HEAD
            } else {
                elems[rng.below(elems.len() as u64) as usize].0
            };
            let ch = (b'a' + rng.below(26) as u8) as char;
            Some(RgaOp::Insert {
                origin,
                id: actor.next_dot(),
                ch,
            })
        }
    }
    fn apply(st: &mut Rga<char>, op: &RgaOp) {
        match op {
            RgaOp::Insert { origin, id, ch } => {
                st.insert_after(*id, *origin, *ch);
            }
            RgaOp::Delete { id, rd } => {
                st.delete(*id, *rd);
            }
        }
    }
    fn dots(op: &RgaOp) -> Vec<Dot> {
        match op {
            RgaOp::Insert { id, .. } | RgaOp::Delete { rd: id, .. } => vec![*id],
        }
    }
    fn value(st: &Rga<char>) -> String {
        st.materialize().into_iter().map(|(_, c)| c).collect()
    }
}

// ------------------------------------------------------------------ document

#[derive(Clone, Debug)]
pub enum DOp {
    Doc(DocOp),
}

pub struct DocumentF;
impl Fixture for DocumentF {
    const NAME: &'static str = "document";
    type State = Document;
    type Op = DOp;
    type Value = DocValue;

    fn gen_op(
        rng: &mut Rng,
        st: &Document,
        actor: &mut Actor,
        vv: &VClock,
    ) -> Option<DOp> {
        let targets = st.reachable_nodes();
        let mut ob = OpBuilder::new(actor);
        let mut pick_target_of =
            |st: &Document, rng: &mut Rng, want: fn(&crate::crdt::document::NodeBody) -> bool| -> Option<crate::crdt::document::NodeId> {
                let cands: Vec<_> = st
                    .reachable_nodes()
                    .into_iter()
                    .filter(|id| st.body(id).map(want).unwrap_or(false))
                    .collect();
                if cands.is_empty() {
                    None
                } else {
                    Some(cands[rng.below(cands.len() as u64) as usize])
                }
            };

        // Weighted choice of operation kinds.
        let roll = rng.below(100);
        let op = if roll < 22 || targets.len() < 2 {
            // map_set at root or a random reachable map
            let map = if rng.chance(1, 2) {
                ROOT
            } else {
                pick_target_of(st, rng, |b| matches!(b, crate::crdt::document::NodeBody::Map(_)))
                    .unwrap_or(ROOT)
            };
            let key = format!("k{}", rng.below(6));
            let kind = match rng.below(4) {
                0 => ChildKind::Map,
                1 => ChildKind::List,
                2 => ChildKind::Counter,
                _ => ChildKind::Reg,
            };
            ob.map_set(map, &key, kind)
        } else if roll < 32 {
            // delete an existing key from some map
            let maps: Vec<_> = targets
                .iter()
                .filter(|id| {
                    st.body(id)
                        .map(|b| match b {
                            crate::crdt::document::NodeBody::Map(m) => !m.is_empty(),
                            _ => false,
                        })
                        .unwrap_or(false)
                })
                .copied()
                .collect();
            if maps.is_empty() {
                return None;
            }
            let m = &maps[rng.below(maps.len() as u64) as usize];
            let keys = st.map_keys(m);
            let k = &keys[rng.below(keys.len() as u64) as usize];
            ob.map_delete_key(*m, k)
        } else if roll < 52 {
            // list insert
            let lists: Vec<_> = targets
                .iter()
                .filter(|id| {
                    st.body(id)
                        .map(|b| matches!(b, crate::crdt::document::NodeBody::List(_)))
                        .unwrap_or(false)
                })
                .copied()
                .collect();
            let (list, origin) = match lists.len() {
                0 => return None,
                _ => {
                    let l = lists[rng.below(lists.len() as u64) as usize];
                    let elems = st.list_elems(&l);
                    let o = if elems.is_empty() || rng.chance(1, 5) {
                        Dot::HEAD
                    } else {
                        elems[rng.below(elems.len() as u64) as usize]
                    };
                    (l, o)
                }
            };
            ob.list_insert(list, origin)
        } else if roll < 60 {
            // list delete
            let lists: Vec<_> = targets
                .iter()
                .filter(|id| {
                    st.body(id)
                        .map(|b| {
                            match b {
                                crate::crdt::document::NodeBody::List(l) => l.len() > 0,
                                _ => false,
                            }
                        })
                        .unwrap_or(false)
                })
                .copied()
                .collect();
            if lists.is_empty() {
                return None;
            }
            let l = &lists[rng.below(lists.len() as u64) as usize];
            let elems = st.list_elems(l);
            let e = elems[rng.below(elems.len() as u64) as usize];
            ob.list_delete(*l, e)
        } else if roll < 78 {
            // counter increment/decrement
            let counters: Vec<_> = targets
                .iter()
                .filter(|id| {
                    st.body(id)
                        .map(|b| matches!(b, crate::crdt::document::NodeBody::Counter(_)))
                        .unwrap_or(false)
                })
                .copied()
                .collect();
            if counters.is_empty() {
                return None;
            }
            let c = &counters[rng.below(counters.len() as u64) as usize];
            ob.counter_add(*c, rng.chance(3, 4))
        } else {
            // register write
            let regs: Vec<_> = targets
                .iter()
                .filter(|id| {
                    st.body(id)
                        .map(|b| matches!(b, crate::crdt::document::NodeBody::Reg(_)))
                        .unwrap_or(false)
                })
                .copied()
                .collect();
            if regs.is_empty() {
                return None;
            }
            let r = &regs[rng.below(regs.len() as u64) as usize];
            let val = match rng.below(3) {
                0 => JValue::Int(rng.range(-500, 500) as i64),
                1 => JValue::Str(format!("s{}", rng.below(50))),
                _ => JValue::Bool(rng.chance(1, 2)),
            };
            ob.reg_write(*r, val, vv)
        };
        Some(DOp::Doc(op))
    }

    fn apply(st: &mut Document, op: &DOp) {
        match op {
            DOp::Doc(d) => st.apply(d),
        }
    }

    fn dots(op: &DOp) -> Vec<Dot> {
        match op {
            DOp::Doc(d) => d.dots(),
        }
    }

    fn value(st: &Document) -> DocValue {
        st.value()
    }
}

/// Registry of every fixture, for the CLI.
pub fn all_fixtures() -> Vec<&'static str> {
    vec![
        GCounterF::NAME,
        PNCounterF::NAME,
        ORSetF::NAME,
        MVRegF::NAME,
        LwwFixture::NAME,
        RgaF::NAME,
        DocumentF::NAME,
    ]
}
