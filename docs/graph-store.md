# Transactional external-memory graph solving

`shark-store` moves the graph frontier, exact values, and restart state into a
disk index. It does not retain the complete graph DAG or its transitions in
memory. The rules/search library remains dependency-free; the separate storage
crate uses [redb](https://github.com/cberner/redb), with 2.6.4 selected in
`Cargo.lock`. This adds redb and its Unix libc dependency to the CLI build.

This page describes the full-key reference backend. The later
[position store](position-store.md) replaces per-row full graph keys with
lossless physical representatives and an exact collision-checked hash index.
It shares the recurrence and checkpoint guarantees; its `pack-position-store`
command uses bounded external sorting to publish the same immutable format.

## Build, interrupt, resume, analyze

```sh
cargo build --release
./target/release/shark tablebase build-store .build/small.r818db --size 2 --cache-mb 1
./target/release/shark tablebase status-store .build/small.r818db --json
./target/release/shark tablebase verify-store .build/small.r818db --json
./target/release/shark tablebase probe-store .build/small.r818db --json
./target/release/shark analyze --size 2 --graph-store .build/small.r818db \
  --tb-cache-mb 1 --depth 0 --nodes 1 --json
```

New stores default to exact capture-prefix normalization. `--plain-graphs`
selects the isomorphism-only reference policy. The 2×2 counts are respectively
94 and 192, both with opening margin +2. Stores can also start from `--load GAME`
or `--size N --drawn HEX`. Values and input-graph actions apply across physical
board sizes.

A resource stop returns failure with a JSON report and a retained checkpoint.
Resume the **same file**, with larger work limits if needed:

```sh
./target/release/shark tablebase build-store .build/small.r818db \
  --max-work 1000 --cache-mb 1 --json
```

Source and policy arguments are optional on resume. Explicit conflicting roots
or policies are rejected. Labeling work can be raised with
`--canonical-branches N`: fully labeled canonical keys cannot change when the
budget increases. Incomplete labelings were never inserted. The larger stored
cap must also be allowed on subsequent opens (`--canonical-branches` for store
commands, `--topology-branches` for play/analyze). The API rejects lowering it.

## Frontier ordering and proofs

Each exact disk key is 49 bytes: one remaining-edge count followed by the six
full graph-key words in big-endian order. This defines a deterministic total
order by edge layer, then complete graph identity. Deduplication compares full
keys; it does not use probabilistic fingerprints.

The durable phases are:

1. **Census:** walk keys in descending order. Every move, including its optional
   exact prefix, leads to a strictly lower edge layer. Newly inserted children
   therefore occur before the restart cursor and will be visited later. The
   disk index performs deduplication; a parent holds at most 100 child keys.
2. **Solve:** walk in ascending order. Recompute legal cuts and their score/turn
   effects; every dependency must already have an exact stored value. No arcs
   need to be stored. A value record contains a solved marker, signed score,
   and two-byte optimal action: four bytes per graph.
3. **Verify:** make a separate ascending pass. Check canonical irreducibility,
   key/layer agreement, complete dependency coverage, score range/parity, the
   Bellman maximum, and the recorded action's optimality. Only the end of this
   pass changes the phase to `complete`.

The recurrence is the [prefix recurrence](capture-normalization.md): if a move
captures `c` boxes and child normalization takes `p`, its candidate is
`c+p+V(core)` when `c>0`, otherwise `-p-V(core)`. Every legal abstract cut is
evaluated; take-all and handout effects are not collapsed just because their
cores coincide.

One durable transaction publishes a batch's graph insertions or scores **and**
the corresponding metadata/cursor. An unfinished parent is discarded. A crash
before commit leaves the preceding checkpoint; a crash after commit leaves the
whole batch. Both cases can be retried without skipped or double-counted work.
An interrupted first initialization can also be retried if it left no tables.
Unrelated or inconsistent existing tables are rejected.

The backend selects redb's v3 format and immediate durability. Its identity
(`R818GX01`) records graph/score semantics, root, normalization, and labeling cap.
The checkpoint records phase, distinct/expanded/solved/verified counts, action
work, and cursor. Database transactions and page checksums protect these fields
and the data together. Checksums alone are insufficient: tests alter a score
through a valid database transaction, and both local probing and full Bellman
verification reject the false value.

`verify-store` invalidates completion before starting a resumable fresh pass.
`build-store` can continue any phase. Incomplete stores cannot supply exact
leaves to `analyze --graph-store` or `play --graph-store`. A completed store's
query uses one immutable transaction and additionally checks its local Bellman
maximum and optimal action. Errors propagate through search; missing coverage
falls back to ordinary search. `reduced_hits` counts successful disk graph hits.
The graph source is retained across interactive hints and board changes.

Completion proves the normalized DAG reachable from the requested root. It is
not a claim of coverage for every raw position; the
[3×3 coverage/repair audit](capture-normalization.md) explains that distinction.

## Resources and concurrency

| Limit | Default | Meaning |
| --- | ---: | --- |
| `--cache-mb` | 16 MiB | Database page cache; 1–1024 MiB allowed |
| `--max-states` | 1,000,000 | Total distinct persisted graphs, including earlier invocations |
| `--max-work` | 10,000 | Graph operations attempted this invocation, across all phases |
| `--max-transitions` | 500,000 | Abstract cuts attempted this invocation |
| `--batch-states` | 64 | Complete graph operations per transaction; 1–4096 allowed |
| `--time-ms` | 2,000 | Cooperative work cap, excluding open/setup |
| `--canonical-branches` | 256 | Labeling allowance per normalization |

Time/cancellation is checked between actions and after labelings. A single
labeling, I/O, or commit can overshoot the cooperative deadline. Previous
complete parents can still commit when the current parent hits a limit.
Attempted work and committed work are reported separately. An action budget
smaller than a parent's action count may require raising that budget before
progress is possible.
Work/action counters cover the three pipeline passes; setup and local
status/probe validation are excluded.

The page cache is not a total RAM limit. Transaction dirtied pages, allocator
state, graph stacks, and filesystem cache are additional. Batch size limits
uncommitted graph work; no whole layer, global state map, or transition list is
allocated by the application. During play, `--tb-cache-mb` sets each selected
disk backend's cache, separately from the search transposition budget.

One process owns a store file at a time. No worker processes, cloud services,
or jobs are launched. The current index is a single transactional B-tree, not a
distributed shard scheduler or a dense one-byte production index.

The [immutable pack exporter](graph-packs.md) provides a compact publication
format and shared concurrent readers. The database remains the mutable solving
index. `solved_prefix_edges` in status identifies values available for a
separately validated lower-prefix export. Such a pack can be published before
verification reaches the source root; it declares that position uncovered when
its value is absent.

## Bounded 3×3 calibration, 2026-10-24

```sh
./target/release/shark tablebase build-store .build/graph-store3.r818db \
  --size 3 --cache-mb 1 --max-states 100000 --max-work 200000 \
  --max-transitions 3000000 --batch-states 128 --time-ms 30000 --json
./target/release/shark tablebase verify-store .build/graph-store3.r818db \
  --cache-mb 1 --max-work 60000 --max-transitions 1000000 \
  --batch-states 128 --time-ms 15000 --json
```

The disk run reproduced the rooted table's **53,559 graphs** and opening
margin **−3**. Census, solve, and verification committed 160,677 graph operations
and 2,132,706 cuts in 1,256 transactions, taking **10.478 seconds** of work.
The file occupied **9,285,632 bytes**, with a **1 MiB configured cache**.

A separate reopened verification pass checked all 53,559 graphs and 710,902
cuts in 3.541 seconds of work (3.564 seconds including process setup). Its
measured peak resident memory was **8,749,056 bytes**. This is process RSS,
not the configured cache and not the operating system's file cache. RSS comes
from the verification process, not the original build. The system `time -l`
wrapper could not read a restricted clock-rate property after the original run;
the completed database and JSON were retained and independently reopened.

Opening analysis from that disk file returns `exact: true`, margin −3, and a
legal `ED` move in one search node with a zero-byte transposition table. The
local measurement record retains commands,
counts, and resource observations.

A bounded comparison against the fully repaired packed reference checked
10,000 deterministic 3×3 queries. The store covered 9,999, with no value or
optimal-action mismatches; one query remained outside this rooted DAG. Sampling
does not prove complete coverage:

```sh
cargo run --release -p shark-store --example audit -- \
  .build/graph-store3.r818db .build/prefix3-complete.r818gt \
  --size 3 --samples 10000 --time-ms 10000
```

These small data fit in the operating system's cache. They do not measure
multi-terabyte random reads, sustained device I/O, multiworker contention, or
full-board label complexity. The full 5×5 state count remains unknown. At 53
bytes of key/value data per historical-scale state, even before B-tree overhead,
this layout would require **4.36 PB**. The [compact index](position-store.md) and
[immutable shards](sharded-packs.md) reduce parts of that footprint. Stronger
reductions, mutable sharding, scalable coverage, and representative calibration remain necessary.
No full 5×5 enumeration or solve was started.
