# Build: a general CRDT replication system with a convergence proof engine, not just a set of data types

Implement a generic framework for state-based or op-based CRDTs (not just one data type — build the composable framework, then implement several: a counter, an OR-set, an RGA/text sequence, and a JSON-document-like nested CRDT combining them), with a gossip-based anti-entropy replication protocol, and a property-testing harness that proves strong eventual consistency for every combination.

## Why brutal
- Individual CRDTs (G-counter, OR-set) are well-documented; composing them into a nested document CRDT (where a JSON-like value can contain maps, lists, and registers, all independently and concurrently editable) while preserving convergence is where real implementations diverge from the papers — merge functions must remain associative, commutative, and idempotent under arbitrary composition, and this is easy to violate accidentally when you compose two correct CRDTs the wrong way.
- Garbage collection of tombstones (needed for OR-sets and sequence CRDTs to not grow forever) requires knowing that all replicas have seen a deletion, which in a gossip network without a central coordinator is itself a distributed consensus-adjacent problem (a causally-stable/stable-vector-clock style approach).
- Op-based CRDTs require exactly-once, causally-ordered delivery of operations (or the algebra breaks); achieving this over an unreliable gossip network without a central sequencer requires careful causal-broadcast implementation, not just "send the op."
- The RGA/sequence CRDT (for collaborative text) has known subtle bugs around concurrent insertions at the same position and concurrent delete-and-edit interactions — this is genuinely difficult to get right and easy to get subtly, silently wrong.

## Requirements
1. A generic CRDT framework: a merge interface, a way to compose CRDTs into nested structures, and at least four concrete CRDTs (grow-only counter, PN-counter, OR-set, and a sequence/RGA CRDT for text) plus a nested document type combining them.
2. Gossip-based anti-entropy replication: peers periodically exchange state/deltas over an unreliable simulated network (packet loss, reordering, partition, variable latency).
3. Causal delivery for any op-based components, implemented via vector clocks or similar, verified to enforce causal order despite network reordering.
4. Tombstone garbage collection with a real causal-stability protocol (not "GC after a fixed timeout," which is unsound) — proven not to remove state a lagging replica still needs to correctly merge.
5. Delta-state optimization (send only the delta since last sync, not full state) with correctness verified equivalent to full-state merge.
6. A property-based convergence test framework as a first-class deliverable, not just ad hoc tests — it should be able to test *any* CRDT you plug into the framework.
7. Performance/overhead measurement: metadata overhead (e.g., tombstones, vector clock size) growth over a long operation history, and how your GC bounds it.

## Harness and tests
- **Strong eventual consistency property test, the centerpiece:** for every CRDT (including the nested document type), generate random sequences of concurrent operations across N simulated replicas with random network partition, message loss, reordering, and delay, then heal the network to full connectivity and assert all replicas converge to an identical state — checked via deep structural equality, not just a hash (so you can see exactly what diverged if it does). Run at least 200,000 randomized scenarios per CRDT type, including the composed nested document. Any non-convergence is a hard fail.
- **Causal delivery under adversarial reordering:** for op-based components, deliberately reorder and delay operation delivery across replicas and verify the causal-order guarantee is enforced (an operation is never applied before its causal dependencies), across many seeded scenarios.
- **Tombstone GC soundness:** verify that garbage collection never removes state needed by a replica that later reconnects after an extended partition — specifically test a replica offline for a long duration (longer than several GC cycles on connected replicas) reconnecting and still converging correctly.
- **RGA concurrent-edit torture:** specifically stress concurrent insertions at the same logical position, concurrent delete-of-a-range-overlapping-a-concurrent-insert, and similar known-hard sequence CRDT cases; verify convergence and that the merged result is a defensible, documented outcome (not corrupted).
- **Delta-vs-full-state equivalence:** verify that delta-based sync produces identical final state to full-state merge across the same operation sequences, for every CRDT type.
- **Metadata growth measurement:** run a long operation history (millions of operations across many replicas with realistic churn) and measure metadata overhead over time, showing GC actually bounds it rather than growing unboundedly.

## Deliverable
A complete, buildable implementation plus the verification harness as a runnable CLI. Use git and commit incrementally so progress is inspectable. Write a README stating: the architecture and why you chose it, the invariants you rely on, your measured results against ground truth or the reference implementation, and an explicit limits section — what this cannot do, and why. Any number in the README you did not actually measure must be labeled unmeasured. Never report a metric you did not compute.

Scope note: this is a multi-day-sized problem for a human team. Do not deliver a sketch, a skeleton, a subset, or a "production-ready foundation". Build the real thing, run the harness, fix what it finds, and iterate until the numbers are genuinely good.

DO NOT ASK ME ANY QUESTIONS. MAKE ASSUMPTIONS. DO NOT STOP UNTIL YOU ARE CONVICTED OF THE PERFECTION OF YOUR WORK
