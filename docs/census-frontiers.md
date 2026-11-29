# Measuring ideal ending frontiers

The existing exact ending solvers improve bounded playing search. Before
changing persistent formats to terminate enumeration at those endings, the
`frontier_census` diagnostic measures how much of a complete small rooted DAG
would actually disappear.

```sh
cargo run --release -p shark-engine --example frontier_census -- --size 2
cargo run --release -p shark-engine --example frontier_census -- --size 3
```

Only 2×2 and 3×3 are permitted. Enumeration has fixed caps of 100,000 states,
one million graph actions, 256 labeling branches per normalization, and a
30-second cooperative cap. Solving has corresponding separate bounded limits.
The diagnostic keeps the complete small DAG in memory; it does not launch a
pruned persistent solver or enumerate a larger board.

It compares three boundaries: the empty graph, closed long chains/even loops,
and all degree-at-most-two component graphs, including short chains and opened
paths. Components connect through coin-to-coin links; ground exits are endpoints
and do not connect otherwise separate chains.

**Boundary scores are assumptions taken from the complete small table.** This
does not implement or independently prove a new graph ending oracle. Traversal
stops at the chosen boundary; ascending recomputation then checks every retained
internal value using the assumed boundary scores. All retained dependencies
must descend and be present. Both small opening values remain +2 and −3.

| Rooted game | Boundary | Rows including boundary | Internal rows if boundary scores were supplied by a separate oracle |
| --- | --- | ---: | ---: |
| 2×2 | Empty only | 94 | 93 |
| 2×2 | Closed long chains/loops | 93 | 89 |
| 2×2 | All degree-two components | 91 | 75 |
| 3×3 | Empty only | 53,559 | 53,558 |
| 3×3 | Closed long chains/loops | 53,559 | 53,537 |
| 3×3 | All degree-two components | 53,558 | 53,365 |

On rooted 3×3, the long-ending boundary saves no materialized rows. The full
component boundary saves one. Even if every component value came from a
separate virtual oracle, it removes only 194 of 53,559 rows, about 0.36%.
Internal graph actions fall from 710,902 to 709,298, about 0.23%. Graph actions
already merge parallel ground-edge labels, as in the production census; they
are not counts of distinct physical edge labels.

The larger relative saving on 2×2 does not transfer to 3×3. Graph sharing and
capture-prefix normalization already make many ending descendants reachable
through other parents. A good playing-search oracle therefore need not remove
many persistent census identities. The observed counts do not justify a new
persistent policy/format at this stage. Mutable sharding and stronger verified
strategic reductions remain priorities.

These are rooted DAG counts, rather than complete arbitrary-position coverage.
The smaller traversals are hypothetical counts, not measured disk footprints,
working-memory savings or pruned solver rates. No full 5×5 ratio, state count,
storage reduction or ETA is inferred. The local measurement record
contains commands, source digests, raw counts and the decision. The diagnostic
ran to completion on both permitted boards and passes formatting and Clippy.
