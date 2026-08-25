//! crdtlab — a composable CRDT framework with a gossip replication engine,
//! causal broadcast, causally-stable tombstone GC, delta sync, and a
//! property-testing harness that verifies strong eventual consistency.
//!
//! See README.md for architecture, invariants, and measured results.

pub mod clock;
pub mod fixtures;
pub mod crdt;
pub mod id;
pub mod rng;
pub mod sim;
