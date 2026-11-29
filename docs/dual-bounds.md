# Retaining proved lower and upper search bounds

The default search cache now intersects full-game lower and upper bounds for
the same complete position key. A later upper-bound visit no longer has to
erase the earlier lower bound, or vice versa. Two meeting bounds certify the
value, while a nonempty interval can tighten later search windows.

```sh
cargo build --release
./target/release/shark analyze --size 3 --tt-mb 2 \
  --nodes 20000000 --time-ms 5000 --json
```

Cold local 3×3 proofs now visit **8,491,289 nodes**, versus 11,377,741 with
single-report replacement, about 25% fewer. Both prove future margin **−3**
with opening `AB`, using a fresh 2 MiB cache and no tablebase. This is a
small-board observation, not a full 5×5 solve or a full-solve rate estimate.

`--no-dual-bounds` and `Searcher::with_dual_bounds(false)` disable new joins.
Already proved facts can still be reused when reconfiguring a live searcher;
construct a fresh instance for a strict comparison. `--dual-bounds` explicitly
enables the default policy.

## Proof provenance and the move witness

Only two reports marked as **full-game bounds** may intersect. Heuristic
horizon reports, even when numerically equal to a true value or to each other,
keep the prior single-report replacement behavior. Mixed full/heuristic
writes also use that replacement behavior. This change does not retain every
old proof against a later estimate, change the horizon evaluator, or merge
incompatible depth-limited estimates.

For full reports `L ≤ V(position)` and `V(position) ≤ U`, the cache retains
`[L,U]`. Further proved reports raise `L` or lower `U`. If they meet, the value
is exact. A conflicting intersection is rejected before replacing the old row,
and analysis returns an error. Valid game bounds cannot conflict.

The move belongs to the **lower-bound contributor**: it establishes a move
whose value is at least `L`. An upper-bound search can supply a useful ordering
hint without showing that the hint attains `U`. When `L = U`, retaining the
lower-bound witness therefore matters for returning an optimal move, not just
the right number. A stronger new lower bound supplies a new witness; an upper
tightening preserves the existing lower witness.

The rule applies to geometric keys, full graph keys and the exact component
solver's separate key namespace. Canonical move encoding/decoding stays at
the cache boundary, so a retained witness is recovered for the caller's board
orientation and corner labels. Future margins remain independent of player
identity and already awarded scores. Only full-game entries survive a new root.

Using two bounds in Dots-and-Boxes search is discussed by
[Barker and Korf, *Solving Dots-And-Boxes*, Transposition Tables](https://content.jbarker.net/papers/Barker_Korf_Dots_And_Boxes.pdf).
The full-only joining policy, compact representation and witness handling above
describe this engine's implementation.

## Memory and diagnostics

Cache capacity is unchanged at the same byte budget:

| Internal data | Bytes |
| --- | ---: |
| Bounds, encoded depth and provenance | 6 |
| Geometric/component entry, including complete 64-bit key and move | 16 |
| Topology entry, including complete 384-bit key and action | 56 |

The bound kind and provenance share a flag byte. Full-game scores on supported
boards are within −25..25, so an additional upper endpoint fits in one signed
byte. The primary score retains its previous width. Horizon entries retain
their encoded main/tactical depth; full bounds do not depend on that depth.
The enclosing tables still size their allocations from the requested budget
and compare complete keys after hashing. These private in-memory layouts do
not change any persistent file, job or database format.

Analysis JSON adds:

- `dual_bounds`: whether new joins are enabled.
- `bound_merges`: stores that introduce or tighten a proved interval/exact
  intersection.
- `dual_hits`: hits on a stored interval or exact value obtained through joining;
  these are included in `table_hits`.

## Validation and measured limits

Tests enumerate valid full intersections throughout −25..25, exercise both
arrival orders, preserve the lower witness when bounds meet or tighten, and
reject contradictory reports without replacing the old cache row. Separate
tests verify that equal approximate reports and mixed provenance never create
a joined proof, including different encoded depths. Layout tests protect the
16/56-byte capacities and full-key collision behavior.

Independent full-score minimax checks every 2×2 mask and both players with
joining enabled, using zero, tiny, ordinary and topology caches. It verifies
both values and optimal physical moves. Limited searches, tactical horizons,
corner-swapped cached moves, score allocations and CLI zero-work behavior are
also checked. Single-report mode reproduces the preceding cold 3×3 node count.
All 174 workspace tests pass in debug and release; Clippy with warnings denied
and formatting checks pass. The original Java reference digest is unchanged.

Two cold 3×3 repeats reverse profile order. Each search gets 20 million nodes,
a cooperative five-second cap and a fresh 2 MiB cache. Both profiles use the
same neutral evaluation, natural ordering, corner symmetry, exact prefixes and
opened/component oracles, with no tactical extension and no tablebase.

| Cache policy | Value / opening | Nodes | Analysis seconds, two runs |
| --- | --- | ---: | ---: |
| Single report | Exact −3 / `AB` | 11,377,741 | 0.827, 0.830 |
| Joined full bounds | Exact −3 / `AB` | 8,491,289 | 0.614, 0.612 |

The joined run stores 28,151 intersections and records 463,260 dual hits.
Separate one-node probes of the previously verified pack confirm the root and
opening-child values. On empty 2×2, node counts fall from 1,428 to 1,346 while
the exact +2 value and optimal opening remain unchanged.

The balanced 18-position benchmark is broader: empty 2×2/3×3 and sixteen
seeded 5×5 positions at 40, 28, 24 and 20 remaining edges. Two passes reverse
order, with fresh 2 MiB caches and a one-million-node cap. Both profiles prove
26 of 36 searches, and all complete values agree. Aggregate analysis time is
0.7172 seconds without joining and 0.7337 seconds with it. Thus the cold 3×3
improvement is not a uniform speedup; the mixed benchmark has a small timing
cost. Budget-limited estimates are not complete-game values.

```sh
cargo run --release -p shark-engine --example corner_bench -- \
  --feature bounds --nodes 1000000 --tt-mb 2 --repeats 2
cargo run --release -p shark-engine --example arena -- \
  --candidate bounds --pairs 64 --seed 18000 --nodes 10000
cargo run --release -p shark-engine --example arena -- \
  --candidate bounds --pairs 64 --seed 18000 --nodes 1000000 --time-ms 10
```

Both arena players use all prior exact reductions and 2 MiB tables; only
joining differs. Each 128-game set swaps the candidate's side on identical
eight-safe-move starts. Fixed-node play finishes **64/64**, mean margin zero.
Timed play finishes **66/62**, mean margin +0.078125. No draws occur. These
samples against one predecessor do not establish stronger general play or a
rating; timings are local and cooperative. Default integration is justified by
preserving proved information and improved cold solving work, with the measured
mixed-case cost retained in the record.

The local measurement record contains
source digests, complete inputs/results, raw paired games, pack verification
reference and limits. Native full-board census size, production execution and
full-solve storage/ETA estimates remain unchanged. No full 5×5 solve or
enumeration was launched.
