# Exact graph reduction and portable tables

The native engine now represents the remaining game as strings and coins.
Each unclaimed box is a coin. Each undrawn interior edge is a link between its
two coins. Undrawn board-boundary edges are indistinguishable parallel links
from a coin to an unscorable ground. Cutting a coin's last link captures it;
cutting an interior link can capture two coins. Captures retain the turn.

The graph preserves all legal choices, including declining an available
capture. Previously claimed boxes and score ownership are absent because
future mover-relative margins depend only on the remaining game.

## A complete small solve

```sh
cargo build --release
./target/release/shark tablebase census --size 2 --output small.r818gt --json
./target/release/shark tablebase verify-graph small.r818gt --json
./target/release/shark analyze --size 2 --reduced-table small.r818gt --depth 0 --nodes 1 --json
```

The direct census visits **192 graph identities**, instead of enumerating all
**4,096 edge masks** and deduplicating afterward. It attempts 917 abstract cuts,
retaining 722 distinct child dependencies. It solves the resulting DAG from
fewer remaining links to more, using the same exact capture/turn recurrence as
the raw backend. The empty 2×2 game has future margin `+2` for the first player.

The complete portable file is **1,349 bytes**, including its header, graph keys,
values, and recommended actions. Loading verifies every dependency and every
Bellman maximum, including that each recommended action is optimal.

A table generated from one board size also applies to larger boards containing
the same remaining graph. The library tests use the 2×2 table to answer all
1,770 5×5 positions with exactly two undrawn edges in one search node. Optimal
canonical actions are mapped back to legal physical edges. Ground links can
choose any equivalent legal boundary edge.

To enumerate a position from a game record or a native edge mask:

```sh
./target/release/shark tablebase census --load examples/handout.r818 --json
./target/release/shark tablebase census --size 2 --drawn 0 --json
```

`--drawn` uses the native horizontal-then-vertical mask, with no invented score
allocation. Loaded game records are validated normally.

## Canonical identity and proof guarantees

Canonicalization partitions disconnected components, refines vertices by
ground count, degree, and neighbor colors, then individualizes remaining color
classes. Literal twins need only one equivalent branch. Component identities
are sorted, so neither physical placement nor component order affects the key.
This permits arbitrary coin permutations beyond the board's eight symmetries.

The in-memory key contains the entire graph in six `u64` words: five coin-count
bits, 75 ground-count bits, and 300 possible interior links. Four bits are
reserved. Hash tables compare the full key; a hash collision cannot supply a
different game's score.

Labeling has a caller-selected branch budget. A truncated result still encodes
a concrete relabeling of the original graph, so it is safe for the search cache;
it may miss an otherwise available match. The persistent census requires
complete labeling for every state and child. A canonicalization budget failure
stops the census, and partial enumerations cannot become solved tables.

Plain graph identity merges isomorphic games. The optional
`census --capture-prefixes` additionally removes optimal capture prefixes with
an exact score offset, retaining two/four-box handout choices. It reduces the
2×2 table to 94 cores and 692 bytes. The
[normalization notes](capture-normalization.md) document its recurrence, complete
3×3 solve, and all-edge-mask coverage audit. A complete **rooted** normalized
DAG need not cover every physical position, so coverage is checked separately.
Neither policy equates all same-valued games or cancels arbitrary components.

## Resource limits and storage

The census defaults to 10,000 states, 500,000 attempted moves, 256 labeling
branches per graph, and two seconds. A partial report describes discovered
states, not the total state space. With `--output`, a partial census returns
failure and leaves any existing output untouched. Enumeration, solving, and
verification share a cooperative time budget; the move cap applies to each
phase. No worker processes are launched.

`verify-graph` defaults to a 64 MiB input-file cap, one million records, ten
million moves, 256 labeling branches, and 30 seconds. Override these with
`--max-bytes`, `--max-states`, `--max-transitions`, `--canonical-branches`, and
`--time-ms`. State/move caps still apply with `--no-time-limit`.
`analyze --reduced-table FILE` uses those loading defaults; its
`--topology-branches` setting selects the verification labeling cap. Verification
time is setup time, separate from the search's `--time-ms` budget.

The plain version-1 file starts with a 64-byte little-endian header (`R818GT01`). It
records maximum coin/link counts, record count, labeling budget, payload length,
and a CRC64-ECMA checksum over header identity and payload. Sorted records store
the coin count, three ground bits per coin, the active adjacency triangle,
one signed score byte, and a two-byte canonical action (`26*a+b`; ground is
vertex 25; `ffff` means no action). Records occupy 4–51 bytes. Padding and
reserved bits must be zero. Exact keys are retained, with no probabilistic
fingerprints or lossy score compression.

Normalized tables use version 2 (`R818GT02`), with policy byte 14 set to 1;
plain files use version 1 and policy 0. The checksum covers that identity.
The record encoding is unchanged; maximum coins/edges describe stored cores.
Unknown or mismatched policies are rejected. Loading automatically selects the
correct recurrence and requires every stored key to be irreducible under its
policy. Probing restores captured score offsets and maps actions into the
original query, including queries larger than the stored core maxima.

The loader checks length/count limits before allocations, rejects malformed,
duplicate, noncanonical, or incomplete records, then verifies their recurrence.
Checksums alone do not certify values: tests deliberately supply incorrect
scores and missing dependencies with valid checksums. Saving flushes a complete
temporary file before atomic publication; the directory is flushed on Unix.

These are **bounded in-memory tools**. Enumeration retains a graph index and
transitions; loading retains decoded records and temporarily the packed input.
The input-file cap is not a total process-memory cap. This format is not a
production external-memory census, distributed checkpoint, or full-board index.
The separate [transactional graph store](graph-store.md) now provides a disk
frontier/index, exact solver, and resumable verifier using the same canonical
keys and recurrence. It does not change this portable file format or make the
packed loader external-memory.
For immutable cached files and solved-prefix publication, see
[graph packs](graph-packs.md). Their block index remains on disk.

## Search-cache measurements

```sh
cargo run --release -p shark-engine --example topology_bench
```

One local bounded release run gave the following results, using a 4 MiB maximum
transposition budget and at most 100,000 search nodes per case:

| Position | Geometric nodes / µs | Graph nodes / µs |
| --- | ---: | ---: |
| Empty 2×2 | 5,988 / 571 | 2,733 / 2,340 |
| Eight-edge 5×5 ending | 3,805 / 251 | 1,745 / 1,856 |
| Opened five five-chains | 48,997 / 5,572 | 5,476 / 12,735 |
| Empty 5×5, node capped | 100,000 / 4,051 | 100,000 / 34,098 |

Graph mode uses threshold 60; hybrid mode uses 24. Each splits the table budget
between geometric and graph entries, rounding each allocation down; actual
combined allocation was 3.75 MiB. Geometric mode used 4 MiB. Timing is machine
dependent. The first three cases were solved exactly; the empty 5×5 case reached
only a depth-five estimate. No full 5×5 solve was attempted.

The graph cache reduces repeated work but labeling costs more CPU in these
cases. It is therefore **opt-in**, using `--topology-edges N` (default 0).
The comparison tool explicitly disables the later opened-ending oracle and
capture-prefix reduction so those historical work counts retain their meaning.
Direct enumeration and reusable precomputed graph values are separate features
and do not require enabling this cache. This small-board reduction factor and
these timings must not be extrapolated to a full-board solve. The
[full-solve estimate](solve-estimate.md) lists the missing measurements.
