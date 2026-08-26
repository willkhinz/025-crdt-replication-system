//! Simulated unreliable network + replicated replica runtime.

use crate::clock::VClock;
use crate::crdt::{Merge, Replicated};
use crate::id::{Actor, Dot, ReplicaId};
use crate::rng::Rng;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;

/// One message in flight. Generic over the fixture so payloads are the exact
/// CRDT states / ops being tested — no serialization shortcut can hide bugs.
pub enum Msg<F: crate::fixtures::Fixture> {
    /// Anti-entropy pull request carrying the sender's knowledge.
    Req { from: ReplicaId, vv: VClock },
    /// Reply: receiver's knowledge + a payload covering what requester lacks.
    Resp {
        from: ReplicaId,
        vv: VClock,
        payload: F::State,
        ctx: VClock,
    },
    /// Causal-broadcast operation envelope.
    Op {
        from: ReplicaId,
        dot: Dot,
        op: F::Op,
        ctx: VClock,
    },
}

impl<F: crate::fixtures::Fixture> Clone for Msg<F> {
    fn clone(&self) -> Self {
        match self {
            Msg::Req { from, vv } => Msg::Req {
                from: *from,
                vv: vv.clone(),
            },
            Msg::Resp {
                from,
                vv,
                payload,
                ctx,
            } => Msg::Resp {
                from: *from,
                vv: vv.clone(),
                payload: payload.clone(),
                ctx: ctx.clone(),
            },
            Msg::Op { from, dot, op, ctx } => Msg::Op {
                from: *from,
                dot: *dot,
                op: op.clone(),
                ctx: ctx.clone(),
            },
        }
    }
}

/// Scheduled message wrapper: ordered by (arrival time, sequence) only.
struct Scheduled<F: crate::fixtures::Fixture> {
    arrive_at: u64,
    seq: u64,
    to: ReplicaId,
    msg: Msg<F>,
}
impl<F: crate::fixtures::Fixture> Clone for Scheduled<F> {
    fn clone(&self) -> Self {
        Scheduled {
            arrive_at: self.arrive_at,
            seq: self.seq,
            to: self.to,
            msg: self.msg.clone(),
        }
    }
}
impl<F: crate::fixtures::Fixture> std::fmt::Debug for Scheduled<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scheduled").field("at", &self.arrive_at).finish()
    }
}
impl<F: crate::fixtures::Fixture> PartialEq for Scheduled<F> {
    fn eq(&self, o: &Self) -> bool {
        self.arrive_at == o.arrive_at && self.seq == o.seq
    }
}
impl<F: crate::fixtures::Fixture> Eq for Scheduled<F> {}
impl<F: crate::fixtures::Fixture> PartialOrd for Scheduled<F> {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl<F: crate::fixtures::Fixture> Ord for Scheduled<F> {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        // min-heap via Reverse at push site
        (self.arrive_at, self.seq).cmp(&(o.arrive_at, o.seq))
    }
}

/// Link-level fault configuration, per direction.
#[derive(Clone, Debug)]
pub struct Faults {
    /// probability numerator/denominator that a message is dropped
    pub loss_num: u32,
    pub loss_den: u32,
    /// min/max one-way latency in ticks
    pub lat_min: u64,
    pub lat_max: u64,
    /// probability numerator/denominator of duplicating a message
    pub dup_num: u32,
    pub dup_den: u32,
}

impl Default for Faults {
    fn default() -> Self {
        Faults {
            loss_num: 1,
            loss_den: 20,
            lat_min: 1,
            lat_max: 6,
            dup_num: 1,
            dup_den: 50,
        }
    }
}

/// Event-driven discrete network: deterministic given the RNG stream.
pub struct SimNet<F: crate::fixtures::Fixture> {
    pub faults: Faults,
    /// Directed blackholes: (from, to) pairs currently partitioned.
    pub blocked: BTreeSet<(ReplicaId, ReplicaId)>,
    heap: std::collections::BinaryHeap<std::cmp::Reverse<Scheduled<F>>>,
    seq: u64,
    pub sent: u64,
    pub dropped: u64,
    pub duplicated: u64,
    pub delivered: u64,
}

impl<F: crate::fixtures::Fixture> SimNet<F> {
    pub fn new(faults: Faults) -> Self {
        SimNet {
            faults,
            blocked: BTreeSet::new(),
            heap: std::collections::BinaryHeap::new(),
            seq: 0,
            sent: 0,
            dropped: 0,
            duplicated: 0,
            delivered: 0,
        }
    }

    pub fn clear_inflight(&mut self) {
        self.heap.clear();
    }

    /// Hand a message to the network at time `now`. Applies partitioning,
    /// loss, duplication, and randomized latency (latency jitter produces
    /// reordering naturally).
    pub fn send(&mut self, rng: &mut Rng, now: u64, from: ReplicaId, to: ReplicaId, msg: Msg<F>) {
        let mut ship = |this: &mut Self, rng: &mut Rng| {
            this.sent += 1;
            if this.blocked.contains(&(from, to)) || this.blocked.contains(&(to, from)) {
                this.dropped += 1;
                return;
            }
            if rng.chance(this.faults.loss_num, this.faults.loss_den) {
                this.dropped += 1;
                return;
            }
            let lat = this.faults.lat_min
                + rng.below(this.faults.lat_max.saturating_sub(this.faults.lat_min) + 1);
            this.seq += 1;
            this.heap.push(std::cmp::Reverse(Scheduled {
                arrive_at: now + lat,
                seq: this.seq,
                to,
                msg: msg.clone(),
            }));
            // Duplication exercises exactly-once handling downstream.
            if rng.chance(this.faults.dup_num, this.faults.dup_den) {
                this.duplicated += 1;
                this.seq += 1;
                let lat2 = this.faults.lat_min
                    + rng.below(this.faults.lat_max.saturating_sub(this.faults.lat_min) + 1);
                this.heap.push(std::cmp::Reverse(Scheduled {
                    arrive_at: now + lat2,
                    seq: this.seq,
                    to,
                    msg,
                }));
            }
        };
        ship(self, rng);
    }

    /// Deliver everything due at or before `now` to `sink`.
    pub fn drain_due(
        &mut self,
        now: u64,
        mut sink: impl FnMut(ReplicaId, Msg<F>),
    ) {
        while let Some(std::cmp::Reverse(s)) = self.heap.peek() {
            if s.arrive_at > now {
                break;
            }
            let std::cmp::Reverse(s) = self.heap.pop().unwrap();
            self.delivered += 1;
            sink(s.to, s.msg);
        }
    }

    pub fn in_flight(&self) -> usize {
        self.heap.len()
    }
}

/// One replicated object at one site.
pub struct Replica<F: crate::fixtures::Fixture> {
    pub id: ReplicaId,
    pub actor: Actor,
    pub state: F::State,
    /// Everything this replica has durably observed (local + merged + delivered).
    pub vv: VClock,
    /// Last knowledge advertised by peers (drives the GC stability frontier).
    pub acked: BTreeMap<ReplicaId, VClock>,
    /// Causal-delivery state (op mode).
    pub seen_ops: BTreeSet<Dot>,
    pub pending: Vec<(Dot, F::Op, VClock)>,
    pub peak_pending: usize,
    pub applied_local: u64,
    pub applied_remote: u64,
}

impl<F: crate::fixtures::Fixture> Replica<F> {
    pub fn new(id: ReplicaId) -> Self {
        Replica {
            id,
            actor: Actor::new(id),
            state: F::State::default(),
            vv: VClock::new(),
            acked: BTreeMap::new(),
            seen_ops: BTreeSet::new(),
            pending: Vec::new(),
            peak_pending: 0,
            applied_local: 0,
            applied_remote: 0,
        }
    }

    /// Generate + apply a local operation, advancing our version vector.
    /// Returns the op (for op-mode broadcast) or None if the generator had
    /// nothing sensible to do.
    pub fn apply_local(&mut self, rng: &mut Rng) -> Option<(F::Op, VClock)> {
        let op = F::gen_op(rng, &self.state, &mut self.actor, &self.vv)?;
        F::apply(&mut self.state, &op);
        let ctx = self.vv.clone();
        for d in F::dots(&op) {
            self.vv.observe(d);
        }
        self.applied_local += 1;
        Some((op, ctx))
    }

    /// Merge an incoming (partial) state whose context is `ctx`.
    pub fn absorb(&mut self, payload: &F::State, ctx: &VClock) {
        self.state.merge(payload);
        self.vv.merge(ctx);
    }

    /// The causally-stable frontier given current acknowledgements:
    /// pointwise minimum over every replica's knowledge (ours included).
    /// Events dominated by the frontier have been durably observed everywhere.
    pub fn frontier(&self) -> VClock {
        let mut f = self.vv.clone();
        for v in self.acked.values() {
            for (&a, &c) in v.0.iter() {
                let e = f.0.entry(a).or_insert(0);
                *e = (*e).min(c);
            }
        }
        f
    }

    /// Run a GC pass against the current stability frontier.
    pub fn gc(&mut self) -> bool {
        let f = self.frontier();
        let before = self.state.meta_bytes();
        self.state.gc_stable(&f);
        before != self.state.meta_bytes()
    }

    /// Try to deliver buffered ops whose causal contexts are satisfied.
    /// Returns number delivered this pass. The causal-order guarantee is
    /// structural: `ctx_satisfied` refuses to apply anything whose causal
    /// dependencies have not already been applied.
    pub fn deliver_causal(&mut self) -> usize {
        let mut delivered = 0;
        loop {
            let mut idx = None;
            for (i, (_, _, ctx)) in self.pending.iter().enumerate() {
                if self.ctx_satisfied(ctx) {
                    idx = Some(i);
                    break;
                }
            }
            let Some(i) = idx else { break };
            let (dot, op, _ctx) = self.pending.remove(i);
            F::apply(&mut self.state, &op);
            for d in F::dots(&op) {
                self.vv.observe(d);
            }
            self.seen_ops.insert(dot);
            self.applied_remote += 1;
            delivered += 1;
        }
        self.peak_pending = self.peak_pending.max(self.pending.len());
        delivered
    }

    /// Is op-context `ctx` satisfied? Every event in ctx other than the op's
    /// own dot must be known. (The op's own dot is the last event of its
    /// author; knowing *earlier* events from that author suffices.)
    fn ctx_satisfied(&self, ctx: &VClock) -> bool {
        for (&a, &c) in ctx.0.iter() {
            let have = self.vv.get(a);
            if have + 1 >= c {
                continue; // we know up to c-1; the op itself provides c
            }
            return false;
        }
        true
    }

    /// Receive an op envelope in causal mode.
    pub fn receive_op(&mut self, dot: Dot, op: F::Op, ctx: VClock) -> bool {
        if self.seen_ops.contains(&dot) || self.vv.includes(dot) {
            return false; // exactly-once: ignore duplicates
        }
        if self
            .pending
            .iter()
            .any(|(d, _, _)| *d == dot)
        {
            return false;
        }
        self.pending.push((dot, op, ctx));
        self.peak_pending = self.peak_pending.max(self.pending.len());
        true
    }
}
