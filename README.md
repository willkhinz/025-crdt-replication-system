# crdtlab

**crdtlab** is a zero-dependency Rust library implementing a *composable* state-based CRDT framework — grow-only and PN counters, an observed-remove set, MV- and LWW-registers, an RGA text sequence, and a nested JSON-like document CRDT built from all of them — together with the causal machinery real replication needs: per-replica dot allocation, version vectors, delta (`delta_since`) sync, causally-stable tombstone garbage collection, hybrid logical clocks, and a deterministic discrete-event network simulator with loss, duplication, reordering latency, and partitions. Its design goal is not "several CRDTs" but one algebra: every type implements the same `Merge`/`Replicated` traits, composition (`Pair`, nested documents) provably preserves the lattice laws, and everything is driven by a seeded xoshiro256++ RNG so any scenario is exactly replayable from its seed.

## Features

- **Generic lattice framework** (`src/crdt/mod.rs`): a `Merge` trait whose implementations must be commutative, associative, and idempotent, plus a `Replicated` trait adding `delta_since(have)`, `gc_stable(frontier)`, and `meta_bytes()`.
- **Composition operators**: `Pair<A, B>` merges two lattices pointwise; `PNCounter` is literally `Pair<GCounter, GCounter>`; `Document` composes OR-set + RGA + MVReg + PNCounter into a dynamic tree of independently-merging nodes.
- **Five concrete CRDT types**: `GCounter` (grow-only event set), `PNCounter` (composed), `ORSet<E>` (observed-remove with explicit removal events), `MVReg<V>` (multi-value register with eager supersede), `LwwReg<V>` (HLC-ordered last-writer-wins), `Rga<T>` (Replicated Growable Array for text).
- **Nested document CRDT** (`Document`): map / list / register / counter node bodies, fully-dotted self-contained ops (`DocOp`) transportable through causal broadcast, materialized `DocValue` view.
- **Causality toolkit**: gap-free per-actor dot allocators (`Actor`), version vectors with merge/dominates/minus (`VClock`), hybrid logical clocks with deterministic actor tie-breaking (`HlcClock`).
- **Delta sync**: every type can ship only what a peer's version vector lacks; the document computes partial per-node deltas.
- **Tombstone GC on causal stability**: tombstones are dropped once the stability frontier (pointwise minimum over all acknowledged replica vectors) covers their removal dot. RGA additionally does payload-drop and run compaction while keeping dead elements as positional anchors.
- **Causal broadcast runtime primitives** (`SimNet`, `Replica`): exactly-once op buffering with structural causal-order delivery, anti-entropy pull/response message flow, link-level fault injection (loss, duplication, jittered latency, directed partitions), and instrumentation (sent/dropped/duplicated/delivered counters, peak causal backlog).
- **Fixture-driven test scaffolding** (`fixtures.rs`): each CRDT teaches the harness how to generate random ops; seven fixtures are registered (`gcounter`, `pncounter`, `orset`, `mvreg`, `lwwreg`, `rga`, `document`).
- **Deterministic reproducibility**: no external crates at all; one u64 seed reproduces any simulation or property scenario bit-for-bit.

## Architecture

```
src/
├── lib.rs            crate root; re-exports modules
├── id.rs             ReplicaId, Dot, Actor (dot allocator), Hlc/HlcClock
├── clock.rs          VClock: observe/merge/dominates/includes/minus
├── rng.rs            xoshiro256++ Rng seeded via splitmix64
├── crdt/
│   ├── mod.rs        Merge + Replicated traits, Pair<A,B>, PNCounter, smoke tests
│   ├── gcounter.rs   grow-only event set (dots), union merge
│   ├── mvreg.rs      multi-value register, eager supersede by write context
│   ├── lwwreg.rs     single-slot register ordered by Hlc
│   ├── orset.rs      adds: elem -> live dots; rems: elem -> removal-dot -> killed dots
│   ├── rga.rs        nodes keyed by creation dot, origin links, alias table
│   └── document.rs   registry of NodeBody {Map|List|Reg|Counter}, DocOp, OpBuilder
├── fixtures.rs       Fixture trait + one generator per CRDT
└── sim/mod.rs        SimNet (event heap + faults), Replica (state+vv+acks+pending)
```

**Key data structures**

- `Dot(actor, ctr)` — globally unique event id; lexicographically ordered for deterministic tie-breaks. All concurrent decisions reduce to comparing dots.
- `VClock(BTreeMap<ReplicaId, u64>)` — highest contiguous counter seen per actor. Powers three things: delta computation (`minus` yields per-actor intervals to ship), causal delivery (`ctx_satisfied` refuses ops whose dependencies are unknown), and GC (frontier = pointwise min over all acked vectors).
- `ORSet`: `adds[k] ∋ d` plus `rems[k][rd] = {killed dots}`. Removals get their own dots precisely so they are summarizable by version vectors — that is what makes stable-GC decidable. An element is live iff it has an add-dot uncovered by any removal record.
- `Rga`: `BTreeMap<Dot, RgaNode>` where each node stores its origin (the element it was inserted after, or virtual `Dot::HEAD`). Concurrent inserts after one origin become siblings ordered by `(Reverse(ctr), actor)`; deletions are OR-set-style tombstone dots; an `aliases` compaction map lets late operations referencing absorbed elements still resolve deterministically.
- `Document`: a flat registry `BTreeMap<NodeId, NodeBody>` rather than a nested tree — nodes are dot-addressed, merge unions the registry and delegates per-body, which is why composition cannot break the algebra.

**Invariants** (the code comments reference these numbers)

- **I1 — Lattice laws**: every `merge` is commutative, associative, idempotent; this alone yields strong eventual consistency under arbitrary gossip orderings.
- **I2 — Exactly-once, causally-ordered delivery**: op envelopes are deduplicated by dot and buffered until their context is satisfiable.
- **I3 — Stable-tombstone GC soundness**: drop a tombstone only when the frontier dominates its removal dot, i.e. every live replica has durably observed the removal.
- **I4 — Determinism**: total orders on dots/siblings/HLCs make every replica derive identical results from identical state.
- **I5 — RGA elements are never structurally deleted**: a causally-stable tombstone may have its payload dropped and its run compacted, but the element survives as an anchor because in-flight inserts may still reference it.

The intended verification loop (per module docs) is a property harness that plugs any `Fixture` into SEC scenarios, law checks, causal delivery, GC soundness, and delta-vs-full equivalence. **That harness does not exist in this tree** — see Limitations.

## Requirements

- Rust toolchain with **rustc ≥ 1.85** (crate uses `edition = "2024"`). Verified with rustc/cargo **1.94.1** (Homebrew, macOS).
- **No dependencies whatsoever** — `Cargo.lock` contains exactly one package. No network access needed to build.

## Build & Setup

All commands below were run verbatim in this working tree:

```sh
cargo build --release        # ok (~3 s)
cargo test --release         # 6 passed; 0 failed
cargo test                   # 6 passed; 0 failed (debug)
cargo clippy --all-targets   # 0 errors, 11 warnings (style-level)
cargo doc --no-deps          # ok; docs at target/doc/crdtlab/index.html
cargo run --release          # prints "Hello, world!" (binary is a stub)
```

There is nothing to configure; the crate builds offline from a clean checkout.

## Usage

The binary is a stub; crdtlab is used as a library. The examples below are adapted from the crate's own passing unit tests (`src/crdt/mod.rs`).

Merging two replicas' states converges regardless of order:

```rust
use crdtlab::crdt::Merge;
use crdtlab::crdt::gcounter::GCounter;
use crdtlab::id::Dot;

let mut a = GCounter::new();
let mut b = GCounter::new();
a.apply(Dot { actor: 1, ctr: 1 });
a.apply(Dot { actor: 1, ctr: 2 });
b.apply(Dot { actor: 2, ctr: 1 });
let (x, y) = (a.clone(), b.clone());
a.merge(&y);           // order does not matter:
b.merge(&x);           // both converge
assert_eq!(a.value(), 3);
assert_eq!(a, b);
```

Observed-remove set semantics (remove kills only the add-dots it observed; a concurrent re-add wins):

```rust
use crdtlab::crdt::{Merge, orset::ORSet};
use crdtlab::id::{Actor, Dot};

let mut a: ORSet<String> = ORSet::new();
let mut b: ORSet<String> = ORSet::new();
a.add(Dot { actor: 1, ctr: 1 }, "x".into());

let mut act = Actor::new(1);
let rd = act.next_dot();
assert!(a.remove(rd, &"x".into()));
b.add(Dot { actor: 2, ctr: 5 }, "x".into()); // concurrent re-add
a.merge(&b);
assert!(a.contains(&"x".into()));
```

Text sequence with delete-and-insert-after-deleted interaction:

```rust
use crdtlab::crdt::{Merge, rga::Rga};
use crdtlab::id::Dot;

let mut a: Rga<char> = Rga::new();
let mut b: Rga<char> = Rga::new();
let n1 = a.insert_after(Dot { actor: 1, ctr: 1 }, Dot::HEAD, 'A');
a.merge(&b);
a.delete(n1, Dot { actor: 1, ctr: 9 });                 // A dies...
b.insert_after(Dot { actor: 2, ctr: 7 }, n1, 'B');      // ...but B anchors there
a.merge(&b);
let s: String = a.materialize().into_iter().map(|(_, c)| c).collect();
assert_eq!(s, "B");
a.validate().unwrap();
```

Building document operations with pre-allocated dots (`OpBuilder`), then replicating by state merge:

```rust
use crdtlab::crdt::document::*;
use crdtlab::crdt::Merge;
use crdtlab::id::Actor;

let mut doc = Document::new();
let mut act = Actor::new(1);
let op = OpBuilder::new(&mut act).map_set(ROOT, "counter", ChildKind::Counter);
doc.apply(&op);

let cid = match &op { DocOp::MapSet { child_id, .. } => *child_id, _ => unreachable!() };
doc.apply(&DocOp::CounterAdd { node: cid, positive: true, d: act.next_dot() });

let mut replica = Document::default();
replica.merge(&doc);
assert_eq!(doc.value(), replica.value());
```

For replication-level usage (anti-entropy pulls, causal broadcast, GC), the building blocks are public — `sim::{SimNet, Faults, Msg, Replica}` plus `fixtures::*` — but **no driver ships with the crate**, so wiring them up currently means writing your own loop (see Measured Results for how this session drove them).

## Running Tests & Benchmarks

Tests (exact commands run):

```sh
cargo test --release
cargo test
```

Output: `6 passed; 0 failed` (lib smoke tests), plus `0 passed` for the stub binary and doctests.

**Benchmarks: none exist in the repository** (no `benches/`, no criterion, no timing harness). Any performance figures in this README therefore come from the ad-hoc measurement driver described below, not from shipped benchmarks.

## Measured Results

Unless stated otherwise, all numbers below were measured in this documentation session on rustc 1.94.1 / macOS. Because the repo ships no harness, the simulation/property numbers were produced by an ad-hoc driver written *outside* this repository that links `crdtlab` as a path dependency and exercises only its public API. Everything is seeded, hence exactly reproducible.

**Unit tests** — `cargo test --release`: 6 passed, 0 failed; 0 bin tests; 0 doctests.

**Lattice-law checks** (driver-generated states: 7 fixtures × 30 seeds × {idempotence, commutativity, associativity} = 90 checks per fixture, 630 total): **0 failures** across all seven CRDT types.

**Delta-vs-full equivalence** (30 seeds × 60 ops per fixture; compare merging full state vs merging `delta_since(mid_knowledge_vv)` into a mid-knowledge receiver): 6/7 fixtures match in 30/30 runs; **`mvreg` mismatches 30/30** — minimal repro (deterministic, library-only):

```text
full state value : [200]
path A (merge full state)       : [200]
path B (catch up via delta)     : [100, 200]   <- superseded sibling resurrected forever
```

Root cause: `MVReg::write` supersedes eagerly using the write-time context, but a delta filtered against the receiver's vector omits both the superseded entry and the supersede information, so the receiving side keeps stale siblings permanently. Replicas that exchange with each other still converge (union semantics); it is the `Replicated::delta_since` contract ("contributes exactly the events `have` lacks") that is violated.

**Gossip simulation** (driver config: 6 replicas × 300 rounds × 25 seeds per fixture; every round each replica issues one local op fanned out to 3 peers over `SimNet` with default faults (loss 1/20, dup 1/50, latency 1–6 ticks) plus 6 anti-entropy pull/responses; afterwards a full-mesh fixpoint sync, then GC with everyone's acknowledgments exchanged). Aggregated per fixture over the 25 seeds:

| fixture | strict-gossip converged | after fixpoint sync | GC value-preserving | msgs delivered / sent | peak causal backlog | meta_bytes before → after GC |
|---|---|---|---|---|---|---|
| gcounter | 0/25 | 0/25 | 25/25 | 172476 / 180000 | 33 | 3116736 → 3116736 |
| pncounter | 0/25 | 0/25 | 25/25 | 172436 / 180000 | 30 | 3119676 → 3119676 |
| orset | 0/25 | 0/25 | 25/25 | 172461 / 180000 | 34 | 4959408 → 133112 |
| mvreg | 0/25 | 0/25 | 25/25 | 172436 / 180000 | 30 | 37224 → 37224 |
| lwwreg | 25/25 | 25/25 | 25/25 | 172578 / 180000 | 33 | 4800 → 4800 |
| rga | 0/25 | 0/25 | 0/25 | 172488 / 180000 | 39 | 8063996 → 7184424 |
| document | 25/25 | 25/25 | 25/25 | 172380 / 180000 | 39 | 9729552 → 9729552 |

(Per-seed message totals were identical across fixtures: sent = 180000, dropped ≈ 8908–9009, duplicated ≈ 3401–3586; the whole battery ran in 8.47 s wall time.)

Reading of these results, each verified with targeted diagnostics:

1. **Lost ops become permanent holes when op-broadcast and vv-advancing state sync are combined** (explains the 0/25 columns). An op envelope lost on all fanout targets leaves the author's state ahead; an anti-entropy pull then merges the sender's version vector into the receiver (`absorb` advances `vv` to the sender's context), so the receiver now *claims* knowledge of an event it never applied. The exactly-once check rejects any retransmission (`vv.includes(dot)`), and `delta_since` filters the event out everywhere ("already known"). Instrumented run (gcounter, seed 1000): every replica's `vv` claimed all 1800 events while its state held only 1725–1754 (holes of 46–75 events); the union of all replicas' event sets was the full 1800, so no data was globally lost — just unreachable by sync. Stuck `pending` buffers remained at every replica. This is a design-level interaction gap, not a violation of I1: each mechanism is individually sound, and nothing shipped in the repo ever combines them (no driver exists).
2. **LWW and document converge** for structural reasons: `LwwReg::delta_since` always ships its single slot, so holes cannot affect the winning value; the document workload collapsed every replica's tree to the empty root map (all six keys repeatedly deleted; see item 4), so equality held trivially.
3. **RGA `gc_stable` reorders surviving text** (explains GC value-preserving 0/25). Run compaction absorbs collected siblings and re-hangs their descendants under the run representative, where they compete by sibling order with the representative's own descendants. Minimal deterministic repro (library-only):
   ```text
   build P,Q(under K2),A(under K1),Z(under K1); delete K1,K2 stably
   pre-gc : "PQZ"
   post-gc: "PZQ"     <- reordered
   ```
   Compaction remains deterministic across replicas (equal inputs give equal outputs), so replicas still agree — but the agreed order differs from the pre-GC order.
4. **Document key deletion is effectively delete-wins against concurrent sets**, contradicting the module doc's claimed add-wins. `DocOp::MapDeleteKey` recomputes its victims from local state at apply time instead of carrying the observed binding set, so whichever replica applies the delete after seeing a concurrent binding records that binding as killed, and merge propagates the kill everywhere. Deterministic two-replica repro converged to `Map({})` on both sides even though one replica concurrently re-set the key. This dynamic is what emptied the documents in the simulation above.
5. **GC shrinks metadata dramatically where tombstones dominate**: OR-set metadata fell ~97% (4959408 → 133112 bytes summed over 150 replica-states) once removals stabilized; RGA fell ~11% (payload drop + compaction; anchors are retained by design per invariant I5).

**Not measured** (labeled unmeasured): accuracy of the `byte_cost()`/`meta_bytes()` heuristics against real wire formats; throughput beyond the 8.5 s battery; behavior under directed partitions (`SimNet.blocked` exists but was never populated during these runs); HLC skew behavior under adversarial clocks (`HlcClock::observe`/`issue` are untested by the suite); memory usage beyond the `meta_bytes` estimates; any production-network performance.

## Fixed during documentation

Exactly one change to source was required:

1. **`src/sim/mod.rs` — missing trait import** (build failure): `Replica::absorb` calls `self.state.merge(payload)`, but only `crate::crdt::Replicated` was imported, so `cargo build` failed with E0599 (`no method named 'merge' found`). Fix: changed line 4 from `use crate::crdt::Replicated;` to `use crate::crdt::{Merge, Replicated};`. After this one-line fix, `cargo build --release`, `cargo test`, `cargo clippy`, and `cargo doc` all succeed. Nothing else in the source tree was modified.

## Limitations & Known Issues

1. **The advertised harness/CLI does not exist.** The crate docs promise a "property-testing harness that verifies strong eventual consistency", `fixtures.rs` says `all_fixtures()` exists "for the CLI", and `lib.rs` points readers here for "measured results" — but there is no CLI (the binary prints `Hello, world!`), no `tests/` directory, no benches, and no cluster driver for `sim`. Only six inline smoke tests exist. The measurements above required writing an external driver.
2. **Mixed op/state replication loses events permanently** (measured, item 1 of Measured Results): combining `Msg::Op` delivery with `absorb`-driven version-vector advancement lets a replica claim knowledge of events it never applied; dedup and `delta_since` then hide those events forever. A correct integration must either gate vv advancement on actual application, buffer ops keyed by dependency rather than dropping them, or use op-mode exclusively until stability.
3. **`MVReg::delta_since` violates its trait contract** under supersede histories (measured; `[100, 200]` vs `[200]` repro). Deltas need supersede/tombstone information to remove entries on the receiving side.
4. **RGA compaction can reorder surviving descendants** relative to the pre-compaction sequence (measured; `"PQZ"` → `"PZQ"` repro). Cross-replica determinism holds; temporal order preservation does not.
5. **Document `MapDeleteKey` is delete-wins**, not the documented add-wins, against concurrent re-sets (measured repro). Fixing it requires carrying the observed victim set inside the op.
6. **Causal buffering never re-scans on its own**: `deliver_causal` is only invoked after a successful `receive_op`; a buffered op whose dependencies later become satisfied stays pending until the next arrival triggers a pass (stuck pending buffers observed in diagnostics).
7. **Unbounded growth in places GC cannot reach**: RGA anchors are retained forever by design (invariant I5); `Document` never structurally removes node bodies, only empties their contents; `GCounter`/`PNCounter` retain all increment events; LWW deltas always ship the full slot.
8. **Untested surface**: `HlcClock` has no test coverage; partition injection (`blocked`) was not exercised; `VClock::fast_forward` and several convenience accessors are unreached by the suite. Clippy reports 11 style warnings (no errors).

Everything else — the lattice algebra, OR-set removal bookkeeping, stable-frontier computation, and the deterministic RNG/network plumbing — behaved as documented under the tests and driver scenarios run for this README.
