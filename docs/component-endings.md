# Exact component endings, including short chains

The default searcher now solves positions made entirely of paths and loops
through a lossless component abstraction. It includes unopened one- and
two-box chains, multiple simultaneous captures, internal openings and handouts.
The older long-chain formula remains the faster first choice when it applies.
Junctions with three or four missing sides stay in ordinary board search.

```sh
cargo build --release
./target/release/shark analyze --load examples/mixed-chains.r818 \
  --depth 0 --nodes 10000 --tt-mb 2 --json
```

This position contains all 25 boxes: a one-chain, a four-chain and four
five-chains. The exact future margin is **+7**, with `AB` an optimal opening.
The one-chain makes the older closed long-chain oracle decline this root.
`--no-component-endings` disables the new solver for comparisons; at depth
zero that comparison returns an estimate. The library equivalent is
`Searcher::with_component_oracle(false)`.

## Representation and complete move set

The remaining strings-and-coins graph has maximum coin degree two. A ground
exit ends a path; separate exits do not join components through an outside coin.
Captured boxes have no remaining edges and disappear. Each live component has
one of four forms:

| Code | Shape | Ground exits | Capturable ends |
| --- | --- | ---: | ---: |
| `C(n)` | Closed chain, including lengths 1 and 2 | 2 | 0 |
| `H(n)` | Half-open path | 1 | 1 |
| `O(n)` | Open path, length at least 2 | 0 | 2 |
| `L(n)` | Closed even loop, length at least 4 | 0 | 0 |

A state is a sorted multiset of these components. The solver includes every
distinct edge cut below. Mirror cuts and cuts in equal components share a
successor.

| Component and cut | Successor components | Boxes captured |
| --- | --- | ---: |
| `C(n)`, either ground exit | `H(n)` | 0 |
| `C(n)`, internal edge after box `i` | `H(i) + H(n−i)` | 0 |
| `H(1)`, last edge | Empty | 1 |
| `H(n)`, capturable end, `n > 1` | `H(n−1)` | 1 |
| `H(n)`, ground exit, `n > 1` | `O(n)` | 0 |
| `H(n)`, other internal edge, `2 ≤ i < n` | `O(i) + H(n−i)` | 0 |
| `O(2)`, only edge | Empty | 2 |
| `O(n)`, either end, `n > 2` | `O(n−1)` | 1 |
| `O(n)`, other internal edge, `2 ≤ i ≤ n−2` | `O(i) + O(n−i)` | 0 |
| `L(n)`, any edge | `O(n)` | 0 |

These rules include opening the middle of a two-chain and declining a capture
to hand out two or four boxes. They make no commitment to collecting an entire
opened chain before playing elsewhere. The value recurrence retains the extra
turn after a capture:

```text
V(S) = max over cuts:
    captured + V(child)   if captured > 0
    −V(child)             otherwise
```

Every physical edge realizes one listed transition, and every listed transition
has a physical realization. Cutting cannot introduce a junction. Induction on
the strictly decreasing number of missing edges therefore preserves both the
complete-game value and the set of optimal actions. After search, the selected
transition is mapped to a legal physical edge by matching its child multiset
and capture count.

## Budgets and exactness

Abstract search uses the caller's existing alpha–beta node, time, cancellation
and transposition-table budgets. `component_nodes` is included in `nodes`, and
`component_hits` in `table_hits`. Table exhaustion replaces entries; it never
allocates a complete component space. With no table the same recurrence works
without caching, though it can require much more work. Recursive arrays are
fixed size, as are the ordinary board-search stacks.

An injective combinatorial rank identifies each multiset. Four component kinds
and a total length of at most 25 have 77,861,272 possible ranks, fitting in
27 bits. Unused invalid forms occupy harmless ranks. A 10,504-byte immutable
count table computes the ranks; it does not enumerate those states. Bit 63
separates their keys from physical edge masks, which use at most 60 bits.
Full keys are compared after hashing into the shared table, so slot collisions
do not equate different positions. This ranking bound is **not** a count of
the complete 5×5 game space.

The physical search maintains a mask of degree-above-two boxes as moves and
capture prefixes are applied. This avoids rescanning unresolved opening and
midgame positions just to reject the component oracle.

As with the other exact endgame solvers, a proof can extend beyond the explicit
board-search depth. In particular, `--depth 0` may still spend its node/time
allowance solving a recognized component game. An interrupted proof returns no
exact claim; the last completed iteration or legal fallback remains available.
Proved bounds survive later roots and remain independent of player identity
and previously awarded scores. Principal variations can stop at an oracle
move when no physical continuation is cached.

## Validation and limits

Tests compare all recognized 2×2 masks with independent full-score minimax,
including optimal physical moves, zero/tiny caches and shared topology caches.
A mixed one-chain/five-chain/four-loop fixture checks all 4,096 subpositions
against that same unreduced reference. Separate transition tests compare both
directions of the physical/abstract correspondence for every 1×1 and 2×2 mask
and sampled 3×3/5×5 positions. Multiset ranks, locally maintained degree masks,
node/time/cancellation limits and junction rejection have independent checks.
A CLI regression proves the 25-box mixed-chain example at depth zero and checks
that disabling the solver restores the unresolved horizon result.

The bounded comparison example is reproducible with:

```sh
cargo run --release -p shark-engine --example component_bench
cargo run --release -p shark-engine --example component_bench -- --nodes 1000
cargo run --release -p shark-engine --example arena -- \
  --candidate components --pairs 32 --nodes 10000
cargo run --release -p shark-engine --example arena -- \
  --candidate components --pairs 32 --seed 9000 --nodes 1000000 --time-ms 10
```

Both arena players use the previous default's capture prefixes and opened-ending
oracle, neutral horizon evaluation, and a 2 MiB table. Only the candidate enables
component solving. The [playing-strength record](playing-strength.md) reports
these measurements separately from the targeted ending benchmark. Faster exact
endings do not establish stronger general opening/midgame play, a rating, or a
practical full-board solve. No full 5×5 solve or enumeration was launched.
