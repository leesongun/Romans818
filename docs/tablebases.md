# Persistent exact analysis

The native engine can now build and consume disk tablebases. The raw backend is a
correctness reference and a useful small endgame table generator. Its raw edge
index is not the compressed state space needed for a practical full 5×5 solve.
The [full-solve estimate](solve-estimate.md) quantifies that distinction.
For direct enumeration and portable storage of graph identities, see the
separate [graph table tools](graph-tables.md). Their format and budgets are
different from the raw-colex backend documented here.

## Small, reproducible end-to-end example

```sh
cargo build --release
./target/release/shark tablebase plan --size 2 --max-remaining 12
./target/release/shark tablebase build .build/tb2 --size 2 --max-remaining 12
./target/release/shark tablebase verify .build/tb2 --max-remaining 12 --values
./target/release/shark analyze --size 2 --tablebase .build/tb2 --depth 0 --nodes 1 --json
```

This completely solves the 2×2 box board's 4,096 edge states. The last command
recovers its exact value and a legal optimal move from disk in one search node.
Without `--values`, verification checks headers, file lengths, and CRC64 checksums;
with it, every available state is also checked against the Bellman recurrence.
Verification returns failure if its requested prefix is missing data or a work
limit prevented a complete check.

Inspecting a stored value directly does not require an invented score allocation:

```sh
./target/release/shark tablebase probe .build/tb2 --drawn 0 --json
```

The reported margin is for the player to move, excluding previously claimed
boxes. `--drawn` uses the native horizontal-then-vertical bit layout, not Shark's
packed three-vector encoding. Normal `analyze --tablebase DIR` can still accept
`--shark`, `--scores`, and `--turn`.

## Index and recurrence

A layer contains every position with exactly `k` undrawn edges. It has
`C(E,k)` states, where `E` is the board's edge count. Remaining-edge masks are
ranked in colexicographic order:

```text
rank({b0 < b1 < ... < b(k-1)}) = C(b0,1) + C(b1,2) + ... + C(b(k-1),k)
```

Rank and unrank are exact integers. Individual ranks fit in `u64`, including
`C(60,30) = 118264581564861424`. Transition-work totals use `u128`, because
the full 5×5 total exceeds `u64`. JSON plan counts are decimal strings to avoid
losing precision in JavaScript clients.

Layers are evaluated from `k=0` upward. Every move reads only layer `k-1`.
A capture adds its boxes and keeps the mover's perspective; a noncapture negates
the child's value. One signed byte stores the exact future margin, in −25..25.
There is no heuristic evaluation, symmetry merging, greedy capture elimination,
or strategic canonicalization in this builder. This simple recurrence is the
reference against which later compressed implementations can be compared.

## Checkpoints, resources, and workers

The manifest fixes the board size, chunk size, index version, and score semantics.
Existing manifests supply unspecified settings on resume; explicit conflicting
settings are rejected. Chunks have deterministic layer/rank identities and a
64-byte versioned header. A CRC64-ECMA checksum covers identity and payload.
Complete chunks are flushed and published by atomic rename; partial temporary
files are never accepted as table data. Directory entries are flushed on the
current Unix platform. Duplicate workers can safely publish identical chunks.

The default chunk holds at most 1,048,576 values. The default invocation evaluates
at most 1,048,576 new states, builds at most 64 chunks, and has a cooperative
60-second cap. Cancellation/time are checked every 256 states. An interrupted
partial chunk is discarded; previously published chunks remain reusable. A
whole next chunk must fit the remaining state budget, so a zero-progress
`state_budget` result may require raising `--max-states` above that chunk's size.

```sh
./target/release/shark tablebase build .build/tb2 --max-remaining 12 --max-states 512
```

Rerunning skips existing chunks only after checking their contents. Corrupt
chunks cause an error; they are not silently overwritten. Resume reports the
next layer and chunk ordinal. For a large existing prefix, use that cursor with
`--layer K --start-chunk N` to avoid repeatedly rechecking the prefix. A task
whose assigned range is complete does not claim the entire distributed database
is complete; run a bounded verification of the desired coverage separately.

Workers are deterministic task partitions. A worker owns chunk ordinals
`i % workers == worker`. The program does not launch processes or services.
Complete the preceding layer before dispatching the next layer:

```sh
# Example task command, started separately for each worker after its inputs exist.
./target/release/shark tablebase build .build/tb2 --layer 8 --workers 4 --worker 0
```

The predecessor reader uses a bounded LRU payload cache (64 MiB by default),
plus a small directory-coverage map. Missing layers cause no per-node file open.
Loaded chunks are validated before use. The reader requires enough cache for
one configured chunk; output buffers add one chunk to builder memory. Geometry,
index tables, cache metadata, and filesystem cache are additional. No whole
layer needs to fit in RAM.

Completed files are immutable inputs. `Reader::refresh()` discovers newly
published layers and drops cached data; search does this at a new analysis root.
A missing position falls back to ordinary search. A corrupt required file is an
error, rather than an estimated or silently trusted exact value. To report an
exact search hit, the reader also checks the local Bellman maximum and recovers
a legal optimal child. A score whose necessary predecessor coverage is absent cannot certify a
recommended move.

## Planning and bounded calibration

```sh
# Pure count/space calculation; this creates no database.
./target/release/shark tablebase plan --size 5 --max-remaining 60 --json

# Small temporary calibration: only 36,051 late-game states by default.
./target/release/shark tablebase bench --size 5 --max-remaining 3 --json
```

Calibration rejects jobs exceeding one million states, irrespective of larger
user-supplied build budgets. Its temporary database is removed on return. The
full-game calculation is never started by `plan` or implicitly by `bench`.

`plan --edge-rate RATE --workers N` reports a compute-only extrapolation from
transition updates per second. Calibration of tiny cached predecessor layers
does not measure large-scale random I/O, strategic reductions, or parallel
efficiency. Treat it as an optimistic reference, not a promised duration.

The `peak_layer_pair_payload_bytes` field is the largest amount of input/output
layer data addressed at one dependency step, not a RAM allocation or a promise
that old layers are deleted. This backend retains all completed chunks. Actual
filesystem metadata, backups, and working copies are additional to reported
payload/header bytes.

## Verification scope

The tests compare every 2×2 stored state and both mover identities with an
independent full-score minimax, including recommended moves. They also check all
1,831 5×5 states with at most two edges remaining, resumable budgets, distributed
and duplicate workers, rank/unrank extremes, missing predecessors, bounded cache
occupancy, corrupt/truncated data, and search error propagation. A deliberately
wrong score file with a valid CRC is rejected by Bellman verification.

A full 5×5 table has not been generated or validated. The scalable compressed
index, storage layout, and representative compressed-kernel calibration remain
required work toward the actual project goal.
