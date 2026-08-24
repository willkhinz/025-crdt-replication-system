//! Replica identities, causality dots, dot allocation ("actors"), and a
//! hybrid logical clock used by the LWW register.

use std::fmt;

/// Identifier of a replica (site) in the simulated cluster.
pub type ReplicaId = u16;

/// A globally-unique, causally-meaningful event identifier: `(actor, counter)`.
///
/// Dots are totally ordered lexicographically for deterministic tie-breaking;
/// the *causal* order of dots is captured separately by `VClock`s.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct Dot {
    pub actor: ReplicaId,
    pub ctr: u64,
}

impl fmt::Display for Dot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}#{}", self.actor, self.ctr)
    }
}

impl Dot {
    /// Sentinel used as the virtual "head" origin of RGA sequences.
    pub const HEAD: Dot = Dot { actor: 0, ctr: 0 };
    pub fn is_head(&self) -> bool {
        *self == Dot::HEAD
    }
}

/// Local dot allocator for one replica. Each local operation that needs a
/// fresh unique event takes exactly one dot; counters are gap-free per actor,
/// which is what makes version-vector reasoning sound.
#[derive(Clone, Debug)]
pub struct Actor {
    pub id: ReplicaId,
    ctr: u64,
}

impl Actor {
    pub fn new(id: ReplicaId) -> Self {
        Actor { id, ctr: 0 }
    }

    /// Allocate the next dot.
    pub fn next_dot(&mut self) -> Dot {
        self.ctr += 1;
        Dot {
            actor: self.id,
            ctr: self.ctr,
        }
    }

    /// Peek at what `next_dot` would return without consuming it
    /// (used to bake dots into ops at generation time).
    pub fn peek_dot(&self) -> Dot {
        Dot {
            actor: self.id,
            ctr: self.ctr + 1,
        }
    }

    /// Consume all dots up to and including `d`'s counter for this actor.
    /// Used when adopting knowledge received from elsewhere about our own
    /// events (should not normally happen in this simulation).
    pub fn fast_forward(&mut self, d: Dot) {
        if d.actor == self.id && d.ctr > self.ctr {
            self.ctr = d.ctr;
        }
    }

    pub fn counter(&self) -> u64 {
        self.ctr
    }
}

/// Hybrid logical clock: (wall-clock millis, logical counter, actor id).
/// Used by the LWW register to impose a deterministic total order on writes.
/// Ties on `(millis, counter)` break on actor id — deterministic across
/// replicas regardless of clock skew between them.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Hlc {
    pub millis: u64,
    pub ctr: u32,
    pub actor: ReplicaId,
}

#[derive(Clone, Debug)]
pub struct HlcClock {
    now_millis: u64,
    last: Option<Hlc>,
    pub actor: ReplicaId,
}

impl HlcClock {
    pub fn new(actor: ReplicaId, start_millis: u64) -> Self {
        HlcClock {
            now_millis: start_millis,
            last: None,
            actor,
        }
    }

    /// Advance with local time and issue a timestamp.
    pub fn issue(&mut self, wall_millis: u64) -> Hlc {
        self.now_millis = self.now_millis.max(wall_millis);
        let mut next = match self.last {
            Some(l) if l.millis >= self.now_millis => Hlc {
                millis: l.millis,
                ctr: l.ctr + 1,
                actor: self.actor,
            },
            _ => Hlc {
                millis: self.now_millis,
                ctr: 0,
                actor: self.actor,
            },
        };
        // Ensure total order even vs. timestamps from other actors with equal
        // (millis, ctr): our own actor id participates in Ord already, but we
        // also make sure a strictly-greater timestamp than anything seen is issued.
        if let Some(l) = self.last {
            if next <= l {
                next.ctr = l.ctr + 1;
            }
        }
        self.last = Some(next);
        next
    }

    /// Observe a remote timestamp so our future stamps dominate it.
    pub fn observe(&mut self, remote: Hlc, wall_millis: u64) {
        if self.last.is_none() || remote > self.last.unwrap() {
            self.last = Some(remote);
            self.issue(wall_millis);
        } else {
            self.issue(wall_millis);
        }
    }
}
