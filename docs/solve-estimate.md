# Estimating a complete 5×5 solve

Raw estimates measured and calculated on 2026-10-23; graph measurements updated
through 2026-10-25. **No full 5×5 solve was run.** The only
5×5 tablebase calibration generated 36,051 late-game states and removed its
temporary files. A full 2×2 table and tiny 5×5 tails were generated in tests.

## Current native backend: a baseline, not the full-solve design

There are 60 edges. The raw-colex backend evaluates all edge masks and all legal
transitions. Its full counts are exact:

| Quantity | Full 5×5 raw backend |
| --- | ---: |
| Edge states | 1,152,921,504,606,846,976 |
| Transition updates | 34,587,645,138,205,409,280 |
| One-byte score payload | 1,152,921,504,606,846,976 bytes |
| Payload plus 64-byte headers at 1 Mi entries/chunk | 1,152,991,873,351,026,752 bytes |
| Chunk files at that setting | 1,099,511,627,809 |
| Largest adjacent-layer payload pair | 232,714,176,627,630,544 bytes |

Thus raw persistent storage is about **1.153 exabytes**, before filesystem
metadata or backups. Even retaining only adjacent layers would address about
233 petabytes at the middle. The current builder does not delete older layers.
The enormous file count is another reason this layout is not a production
full-game design.

A release-mode bounded calibration produced:

| Measurement | Result |
| --- | ---: |
| Remaining-edge layers | 0 through 3 |
| States written | 36,051 |
| Transition updates | 106,260 |
| Build time | 0.031232875 seconds |
| Update rate | 3,402,184 updates/second |
| Configured predecessor cache | 64 MiB |

At that measured rate with ideal linear scaling across 64 workers, the raw
full job would take approximately **5,034 years of wall time**. The small
calibration fits completely in cache; large-layer I/O would make that projection
worse. Recursive search nodes/second and tablebase transition updates/second
are different units and must not be substituted for each other.

The exact plan and this local calibration are saved in the ignored files
`.build/tablebase-full5-plan.json` and `.build/tablebase-calibration.json`.
They can be regenerated without starting the full computation:

```sh
./target/release/shark tablebase bench --size 5 --max-remaining 3 --json
./target/release/shark tablebase plan --size 5 --max-remaining 60 \
  --edge-rate 3402184.397049583 --workers 64 --json
```

## A Shark-scale planning target

The supplied Java application's About text reports **82,188,581,754,034
positions analyzed**, covering all `2^60` edge positions. That is a historical
source claim, not a count reproduced by the native implementation. Its core,
corner, side, capture, and strategic reductions are much stronger than geometric
symmetry alone. Matching that count would require about a **14,028× reduction**
from the raw state space; the eight square symmetries alone are insufficient.

If a new reduced solver stored one byte per historical-scale state, its score
payload would be **82.19 TB (74.75 TiB)**. Two to three payload-equivalent copies
for retained results, scratch, and backup would be roughly **164–247 TB**, plus
indexes and filesystem overhead. Actual native compression ratios, slice counts,
and peak scratch space must be measured after the reduced format exists.

The new small-table graph format explicitly stores exact keys and optimal
actions, using 4–51 bytes per record. It is **not** the hypothetical one-byte
indexed production layout above. At 51 bytes per historical-scale state it
would require about **4.19 PB** before scratch and backups. The in-memory census
and loader also cannot operate at that scale. A dense or otherwise compact
external index remains essential; a packed portable file alone does not make
the historical-size job feasible.
The later transactional disk index supplies that external access path at small
scale; it uses 53 bytes per graph before tree overhead, so compact indexing and
sharding are still required for economical full-board storage.

The following are **assumed reduced-state rates**, not measured performance of
implemented compressed code. With 64 independent workers and ideal scaling:

| Reduced states/sec per worker | Compute-only build time |
| ---: | ---: |
| 50,000 | 297 days, about 10 months |
| 100,000 | 149 days, about 5 months |
| 250,000 | 59 days, about 2 months |

This explains why a months-long project is plausible **after effective strategic
compression**, but does not establish that the current engine achieves it.
Full recurrence verification is another comparable pass in the worst case;
restarts, planning passes, transfers, and contention add time. For a complete
build plus equally expensive verification, the scenario becomes roughly
4–20 months before other overhead.

The estimate is also sensitive to layout. For example, ten useful one-byte
child reads per reduced state would mean about 822 TB of useful reads, before
writes. Uncached page-sized random reads could amplify that enormously. A small
cached tail benchmark cannot predict such behavior. The production design needs
slice locality, bounded caches, large pack files, independent worker ranges,
and measured representative input/output rates.

## Useful smaller native tails

These counts come from the implemented planner, at the default chunk size:

| At most this many undrawn edges | Stored states | Payload + headers |
| ---: | ---: | ---: |
| 3 | 36,051 | 36,307 bytes |
| 4 | 523,686 | 524,006 bytes |
| 5 | 5,985,198 | 5,985,902 bytes |
| 6 | 56,049,058 | 56,052,834 bytes |
| 7 | 442,255,978 | 442,283,370 bytes |
| 8 | 3,000,876,823 | 3,001,060,439 bytes |

Only the first row was calibrated here. The other rows are pure counting
results, not jobs started. Such tails can supply exact search leaves while the
compressed full-game solver is developed, but they are not a substitute for it.

## Graph reduction evidence, 2026-10-24

The implemented graph census directly enumerates isomorphism classes. A
complete 2×2 run produced 192 states, 917 attempted cuts, and 722 distinct child
dependencies; its verified portable table is 1,349 bytes. Exhaustive independent
minimax checks cover every physical 2×2 edge state and its recommended action.

Two additional release runs were explicitly capped at 10,000 discovered states,
500,000 attempted moves, and two seconds, with no output table requested:

| Source board | Stop | Discovered states | Attempted cuts | Enumeration seconds |
| --- | --- | ---: | ---: | ---: |
| 3×3 | State budget | 10,000 | 56,034 | 0.079254167 |
| 5×5 | State budget | 10,000 | 24,968 | 0.088911167 |

These are incomplete breadth-first prefixes near the opening, not counted
complete spaces, solved values, or representative full-job throughput. The
5×5 prefix contains only layers with 56–60 links remaining. Neither run wrote
an exact table or continued beyond its cap. Reports are saved in ignored
`.build/graph-census-{2,3-prefix,5-prefix}.json`; the complete small table is
`.build/graphs2.r818gt`.

The [graph-cache comparison](graph-tables.md#search-cache-measurements) also
shows fewer nodes but more CPU in several bounded searches. No full-board
compression ratio or months-long runtime claim can yet be derived from this
implementation.

## Exact capture-prefix evidence, 2026-10-24

The [prefix normalizer](capture-normalization.md) preserves the last two/four-box
handout decision and carries removed captures as an exact score offset. On 2×2,
it reduces the graph table from 192 records / 1,349 bytes to 94 / 692 bytes.

A complete rooted normalized 3×3 DAG has 53,559 cores, 710,902 attempted cuts,
559,685 distinct transitions, and a 622,864-byte verified table. Enumeration
took 2.543 seconds locally; the complete enumerate/solve/verify/save job took
5.252 seconds and proved opening margin −3.

Root-DAG completion does not itself certify all physical queries. A separate
exhaustive audit checked every one of the 16,777,216 3×3 edge masks, adding 45
cores for one missing subgame. The repaired table has 53,604 cores, occupies
623,404 bytes, and answered every query with a value and legal action. After
1.414 seconds of loading, the audit/repair/final verification/save took 47.592
seconds. The audit was capped at 120 seconds and refuses exhaustive sizes above
3×3. It was not a 5×5 computation.

The physical capture kernel also improved bounded paired games against the
previous player, but playing time and census/coverage throughput are distinct
measurements. None of these small jobs measures external sorting, large-index
reads, sharded storage, worker scaling, or the full 5×5 state count. They cannot
replace the conditional historical-scale estimate with a native months claim.
Counts, commands, and file checksums are retained in the
local measurement record.

## External-index calibration, 2026-10-24

The [transactional graph store](graph-store.md) now performs the normalized
census, exact solve, and separate verification through an on-disk B-tree. With
a 1 MiB configured cache, a complete rooted 3×3 run stored 53,559 graphs in
9,285,632 file bytes. Its 160,677 graph operations and 2,132,706 cuts took
10.478 seconds. A reopened full verification took 3.541 seconds of work and
peaked at 8,749,056 bytes of process resident memory. The page cache is only
part of process memory; operating-system file cache is additional.

This measures approximately 5,112 **completed graph records per second for the
whole census/solve/verify cycle**, not a rate for one pass or one transition.
At exactly the historical 82,188,581,754,034-state count, the 53-byte key/value
payload alone would be 4,355,994,832,963,802 bytes (4.36 PB), before tree overhead,
scratch, and copies. That count has not been reproduced for the new normalizer.

As a deliberately conditional arithmetic comparison, retaining that count and
this tiny-cache **whole-cycle** rate gives about 2,908 days (8.0 years) with
64 ideally independent workers, or 182 days with 1,024. The current single-file
backend does not implement that multiworker partitioning. These numbers assume
identical state costs, warm small-file behavior, no contention, and ideal
scaling; none is established for full 5×5. They are not native full-solve ETAs.
In particular, the measured disk prototype does not substantiate the earlier
50,000–250,000 states/second/worker scenario.

The external index removes the whole-DAG RAM requirement, but compact indexing,
stronger reductions, sharding, and representative large-data measurements remain
essential to a credible months-long plan. The
local measurement record preserves the
calculations and source observations. No full 5×5 job was started.

## Compact immutable publication, 2026-10-24

The [graph pack](graph-packs.md) now stores the rooted 3×3 result in 365,981 bytes
for 53,559 values: 25.37 times smaller than the mutable 9,285,632-byte database.
It uses one signed score byte, exact prefix-coded keys, and a disk block index;
optimal moves are recovered from child values. The mutable index remains
necessary during solving and is not deleted by export.

A bounded revalidating export took 2.064 seconds of work. Reopened pack
verification took 1.911 seconds and peaked at 3,407,872 bytes of process RSS
with a 1 MiB cache. Concurrent-process tests and independently checked lower-layer
exports work. These are shared inputs for future workers; task execution,
result ingestion, physical shards, and distributed phase barriers were not yet
implemented at that milestone. Physical publication shards are measured below.

At block size 512, the exact format bounds are
`256 + 4*N + 81*ceil(N/512)` through `256 + 51*N + 81*ceil(N/512)` bytes. At the
historical state count that is about **342 TB–4.20 PB** for a single published
pack, before mutable-index storage, staging, backups, or retained generations.
The bounds reflect the codec; they are not predictions for the native 5×5
state count or key distribution. The measured 3×3 average of 6.83 bytes per
record must not be extrapolated to full-board storage.

The native reduced count and representative large-data/worker rates remain
unknown. This compact publication step does not establish the earlier
conditional months-long scenario. No full 5×5 solve or enumeration was launched.

## Compact mutable indexing, 2026-10-24

The [position store](position-store.md) retains one ranked physical board mask
per canonical graph, plus a score byte. Nine-byte edge/hash bucket keys select
candidates, and full reconstructed graph identities resolve every collision.
This preserves the exact state space and recurrence while reducing the maximum
5×5 key/value payload from 53 to 18 bytes per graph, before database overhead.
At the historical count, the 18-byte payload scenario is
**1,479,394,471,572,612 bytes (1.48 PB)**. This is a codec upper bound for that
chosen count, not a predicted native state count, index overhead, or final
storage requirement. It remains far larger than a hypothetical dense score
index. At that milestone, mutable sharding and worker coordination were unfinished.

The same 53,559-core rooted 3×3 proof took 14.795 seconds across all three
passes, or about 3,620 completed graphs/second for the whole pipeline. Its
693,621 key/value bytes are 75.6% below the full-key reference, and its
1,627,736 occupied table bytes are 51.7% lower. The final closed file retains
8,433,664 bytes of capacity; a 4,608,000-byte measurement while the database is
open does not describe its final size. Reopened verification took 4.831 seconds
with 9.08 MB peak process RSS. The implementation reduces index data and pays
additional CPU to reconstruct identities.

For comparison only, this small whole-cycle rate and the historical count give
4,106 days with 64 ideal workers, or 257 days with 1,024. Neither worker
partitioning nor identical full-board state costs are established. The native
full-board count, representative I/O and cache behavior, stronger value
reductions, and parallel worker rates remain unknown. These arithmetic scenarios
are not native full-solve ETAs. Detailed observations, including spare-capacity
and compaction diagnostics, are in the
local measurement record.
No full 5×5 solve or enumeration was launched.

## Publication from the compact mutable index, 2026-10-24

The compact index now publishes immutable packs directly through an online
external sort. A 53,559-core 3×3 export took 3.767 seconds with a 1 MiB record
buffer and database cache, fan-in two, 5,355,996 peak logical staging bytes,
and 7,569,408 bytes process RSS. It produced exactly the same 365,981 bytes as
the full-key exporter. Reopened verification took 1.939 seconds with 3.52 MB RSS.
These are small warm-cache observations, not large-data or worker rates. The
local measurement record preserves
the source, commands, counters and byte comparison.

Memory, open inputs and live sort files are bounded independently of the number
of initial runs. That removes an unbounded file-count problem, but a whole-index
sort remains expensive. Each temporary row has a fixed 49-byte full key plus
one score byte. For a chosen `N`, the final sorted run contains exactly `50*N`
payload bytes. When more than one run is needed, the final merge holds all input
rows and its completed output before deleting inputs: at least `100*N` payload
bytes are then live, plus headers. The source database, existing destination,
filesystem allocation/metadata and other retained generations are additional.

At the **historical count, not a measured native count**, one final run alone
would contain 4,109,429,087,701,700 bytes (4.11 PB), and the final merge's two
copies would contain 8,218,858,175,403,400 bytes (8.22 PB), before the extra
storage above. For block size 512 and fan-in 16, the code's conservative bound
on logical staging through sorting and pack writing is:

```text
max(100*N + 32*(64*15+2),
    101*N + 288 + 81*ceil(N/512),
    256 + 51*N + 162*ceil(N/512))
```

This is 8,314,049,247,630,581 bytes (8.31 PB) in that conditional scenario. It
combines worst-case pack-key widths with bounded run headers, and is not a
prediction of actual key distributions or total storage. Export rejects a job
that exceeds its configured scratch cap and preserves the previous destination.

Physical publication shards and coordinated workers were the next constraints
after this milestone. The direct exporter establishes a verified
bridge from compact mutable results to shared immutable inputs; it does not
establish a native full-board count, a months-long ETA, or an economical single
global sort. No full 5×5 solve or enumeration was started.

## Physical publication shards, 2026-10-24

The [sharded publisher](sharded-packs.md) now sorts one remaining-edge/hash
partition at a time. An immutable paged catalog provides exact lookup and
dependency verification across the parts. A per-part record cap is enforced;
no uniform hash distribution is assumed. Separate limits cover transient data
and the new catalog plus completed output.

The same rooted 3×3 proof exported into 293 parts and a catalog totaling
583,439 bytes in 5.765 seconds, with 8.29 MB process RSS. Peak transient staging
fell from 5,355,996 to 37,642 bytes, about 142 times smaller. Publication grew
59.4% because partition headers, rounded blocks and key-prefix resets add
overhead. Reopened full verification took 2.294 seconds with a 1 MiB payload
cache, one open part file and 5.47 MB process RSS. A 10,000-query comparison had
zero incorrect scores/actions and the same one explicit coverage gap as its
rooted source. Detailed local measurements
include commands and checksums. These are small warm-cache observations.

Replacing `N` by the enforced largest partition `L` in the earlier staging
bound gives 101,158,562 bytes at `L=1,000,000`, block size 512 and fan-in 16.
Completed output accumulates separately, and source data, old generations and
filesystem overhead remain additional. Sharding therefore removes the mandatory
whole-table sort footprint; it does not remove the solving index or accumulated
published data.

With `B=16`, a physical 5×5 root has at most `61*65536 = 3,997,696` catalog
slots and a 255,852,800-byte catalog. At the **historical count**, even the
average would be 20,558,987 records per slot. The largest partition must contain
at least 20,558,988 records; its actual maximum is unknown. The default
one-million record cap consequently cannot publish that scenario. Larger caps
and explicit scratch/artifact budgets would be required. Millions of potential
part files still require representative filesystem and I/O measurements.

For chosen `N`, nonempty parts `P` and total blocks `Q`, format bounds are
`catalog_bytes + 256*P + 4*N + 81*Q` through
`catalog_bytes + 256*P + 51*N + 81*Q`. With 512 records per block,
`ceil(N/512) <= Q <= ceil(N/512)+P-1`. This is still a hundreds-of-terabytes to
petabytes conditional published footprint at the historical count, before the
mutable database, scratch, copies or retained generations. The new sharding
does not establish a native count or months-long ETA.

At that milestone the mutable index remained one file with one writer. Worker
tasks and ingestion were the next step, now implemented below. Distributed
restart/barriers, scalable coverage completion, stronger
reductions and stronger general play remain unfinished. No full 5×5 solve or
enumeration was launched.

## Independent reduced-graph workers, 2026-10-24

[Portable jobs](graph-workers.md) now split each nonempty edge layer into
bounded input files. Workers compute independently from shared lower catalogs;
ordered ingestion commits score rows, source progress and replay receipts
together. A bounded local coordinator supports interruption and restart, followed
by separate full verification. It does not distribute the mutable census or
verification, and does not implement remote scheduling or leases.

The complete 2×2 worker flow took 4.249 seconds with two processes. A 3×3
invocation stopped at its 60-second cap after 53,522 of 53,559 rows; a resumed
invocation solved the final 37 rows and completed verification in 24.526 seconds.
Its published pack is byte-identical to the existing reference. This is about
84.53 seconds of invocation time excluding the gap, compared with 14.795 seconds
for the earlier serial whole cycle without the extra publication stages. The
workflow establishes restart and correctness, not a parallel speedup or a
representative large-data rate. The local measurement record
preserves the failed deadline run and successful resume.

Job inputs store at most eight physical-rank bytes per graph; results store one
score byte. At chosen `N` records and `J` jobs, their combined data/header bound
is `9*N + 512*J`, before manifests, job listings, progress, receipts, the source
database, published catalogs, retained generations or filesystem overhead.
At the historical count, `9*N` is 739,697,235,786,306 bytes, about 740 TB.
The 28-byte receipt key plus 544-byte value adds `572*J` key/value bytes before
tree overhead. Neither is a measured full-board footprint.

With the default `K=100,000` rows per job, the historical scenario would need at
least 821,885,818 jobs, hence 1,643,771,636 job/result files. Their headers alone
would add at least 420,805,538,816 bytes and receipt key/value data at least
470,118,687,896 bytes, before tree and filesystem overhead. The file count is
itself impractical. Default state/task/artifact limits reject such a launch;
raising budgets alone does not solve the layout problem. For `P` nonempty
edge/hash partitions, `max(P,ceil(N/K)) <= J <= ceil(N/K)+P-1`. Coarser jobs or
packed task/result containers, worker checkpoints and lifecycle management
remain necessary.

That runner republished each lower prefix and retained old generations. The
incremental catalogs below remove those repeated data copies. Publication and
the one-writer mutable pipeline remain serial costs. Mutable sharding,
task/result lifecycle management, automatic repair
after failed verification, scalable coverage, representative calibration and
stronger general play remain required. No full 5×5 solve or enumeration ran.

## Incremental lower catalogs, 2026-10-24

The [incremental publisher](incremental-shards.md) reuses immutable old parts and
verifies only new layers against their union. Version-two descriptors carry
individual generation references; old payloads are neither rewritten nor
rescanned during updates. The separate full verifier still checks all data.

The rooted 3×3 two-worker flow completed in 35.466 seconds, compared with the
previous capped-and-resumed 84.530 seconds. The latter includes interruption
and retry overhead, so this is a workflow observation rather than a controlled
parallel speedup. All 23 lower publications together used 6.355 seconds of
command duration. Census/verification used 13.987 seconds, and per-job ingestion
10.741 seconds. Worker-command durations overlap other commands and must not be
added as wall time. The earlier serial whole cycle without publication remains
faster at 14.795 seconds. Data fit in system cache.

Before final publication, 292 distinct current parts held 557,234 logical bytes;
the previous workflow retained 3,194 part files / 5,370,375 bytes, including
interrupted work. Final publication reused all 53,558 prior rows and added the
root with 26,205 new logical bytes in 0.0199 seconds. The full catalog/parts
still total 583,439 bytes. Reopened verification took 2.230 seconds and checked
710,902 cuts; a separate pack matches the earlier reference byte for byte.

Transient sorting still depends on the largest new partition `L`, not the full
old/new table. The artifact cap covers the new catalog plus new parts; reused
data is additional. Record/cut work during a sequence of successful updates no
longer repeats every lower prefix, but descriptor tables are copied and their
checksums rebound each time. There is no per-record size improvement: the same
conditional hundreds-of-terabytes/petabytes bounds apply to a chosen historical
count. Generation references reuse storage rather than making all old generations
safe to delete; current catalogs may still require them.

This removes a publication bottleneck, not the serial census/ingestion/verification
or impractical default task-file count. Mutable sharding, packed task/result
containers, safe data retirement, worker recovery/dispatch, stronger reductions,
representative calibration and stronger general play remain unfinished. Details
are in the local measurement record.
No full 5×5 solve or enumeration was launched.

## Score recovery without repeating census, 2026-10-24

[Recovery epochs](worker-recovery.md) now logically invalidate old mutable
scores with a constant-size metadata transaction. A restart can retain the
committed successful verifier prefix `P` of `N` rows. Successful recovery then
evaluates and verifies the `N-P` suffix, while retaining the census. Jobs and
receipts from earlier epochs are rejected. All earlier files remain allocated
until a separate safe-retirement mechanism is implemented.

Workers can explicitly reuse a previously published closed snapshot even when
it contains higher layers. Only strictly lower child values are read; each
parent is recomputed. This avoids copying an enormous verified prefix merely
to restart near the end. Publishing from the mutable source remains gated by
its fresh cursor and independent recurrence checks.

A bounded rooted 3×3 calibration retained 53,504 verified rows and recovered the
remaining 55 in 1.120 seconds through 23 jobs and two workers, without new
catalog/part files. Native recovery performed exactly 110 graph operations in
0.033 seconds. Preparing the prefix checkpoint took 6.669 seconds and a separate
whole-source validating export took 3.604 seconds; those costs are not included
in the recovery times. The pack is byte-identical to the previous reference.
Tests separately repair actual false worker scores with valid checksums.

These small cached observations do not change the full-board count, conditional
storage bounds or unmeasured large-data rate. New recovery job/result files and
receipts add storage; worker database capacity grew from 4,337,664 to 6,238,208
bytes in this sample. Constant-size invalidation does not imply constant-time
recomputation or fixed database capacity. Automatic fault attribution, mutable
sharding, packed task/result lifecycle, remote dispatch, scalable coverage,
stronger reductions and stronger general play remain unfinished. The
local measurement record retains
commands, resource observations and reference digests. No full 5×5 solve or
enumeration was launched.

## Packed task volumes and worker checkpoints, 2026-10-24

The [packed task path](packed-jobs.md) now removes the requirement for one input
and one result file per logical task. Worker score chunks and CRCs checkpoint
within a task; source task/volume receipts also resume without rescanning the
committed payload prefix. Input bounds become `8*N + 288*J + 256*V` for `V`
volumes, and complete result key/value bytes are
`N + 352*J + 16*sum(ceil(task_rows/4096)) + 314*V`. Database pages, spare capacity,
source receipts/cursors, indexes, catalogs and retained generations are extra.

The bounded rooted 3×3 workflow takes 37.403 seconds and uses 48 input/result
files for 293 logical tasks, versus 586 individual files previously. It does
not improve on the previous 35.466-second workflow time in this observation.
Result containers retain 103,927,808 bytes of file capacity and 43,843,584
filesystem-allocated bytes for 168,919 key/value bytes, illustrating why payload
arithmetic alone is insufficient. Both its full pack and a separate coarse-task
recovery pack match the earlier reference. The latter exercises a 6,157-row
task through stops at row 4,090 and crosses score-chunk boundaries during worker
and source resume. These are small cached measurements, without parallel-scaling
or large-device throughput claims.

At the conditional historical count and `K=100,000`, take at most 61 nonempty
layers and 976 edge/hash partitions (four routing bits). A conservative nominal
task bound is `J0=ceil(N/K)+975=821,886,793`. Volume boundaries can add at most
one task per volume. When the index-scratch cap is nonbinding, every nonfinal
volume leaves fewer than 296 unused bytes. For a volume cap `B`, this gives
the conservative bound
`V <= floor((8*N+288*J0+61*(B-295))/(B-839))`.

| Conditional volume cap | Upper input/result volumes | Upper input/result files |
| --- | ---: | ---: |
| 256 MiB | 2,450,361 of each | 4,900,722 |
| 1 GiB | 612,634 of each | 1,225,268 |
| 8 GiB | 76,632 of each | 153,264 |

These are codec/layout scenarios, not measured native counts or launch settings.
They assume the stated partition/task limits and enough index scratch. Larger
volume and result-data budgets must be explicit; other default caps still
reject a historical-scale job. Larger tasks can reduce task metadata further:
`K=100,000,000` gives a minimum 821,886 nominal tasks, with partition and volume
splits additional. Within-task checkpoints now make such coarse scheduling
possible, but cold-data rates, database growth and stage bottlenecks are still
unmeasured. The score/rank payload remains up to about 740 TB at the chosen
historical count. This does not establish a months-long ETA.

Packed tasks and worker checkpoints addressed the per-task file/process
layout at that milestone, while leaving mutable sharding, resumable preparation, safe retirement,
remote dispatch, native space counting, scalable coverage and stronger general
play unfinished. The local measurement record
retains the quota stops, resume evidence and reference digests. No full 5×5
solve or enumeration was launched.

## Resumable input preparation, 2026-10-24

New packed input now uses [resumable preparation](preparation.md). A constant-size
source/census/epoch checkpoint retains rank and task-CRC progress, index-copy
position and the published prefix. Sealed volumes can be consumed before the
rest of a layer is prepared. A crash redoes only the current uncommitted batch
and index-copy chunk; it does not recopy or relabel already published volumes.
This removes the need for an entire huge layer to finish in one preparation
invocation. It does not distribute preparation or the mutable census/verifier.

The immutable volume/result bounds above are unchanged. The journal adds 1,026
key/value bytes per layer before table pages and spare file capacity, plus
temporary rank/index staging. Preparation reserves 2,048 manifest bytes and
26 listing bytes per volume when checking the artifact bound. The journal's
physical file size is separate from that cap. Cache and durability costs also
remain additional.

On rooted 3×3, seven 1,000-row-capped calls prepare a 6,157-row layer in 1.902
seconds of command time. Two of three volumes are computed/ingested before
preparation finishes, and injected uncommitted writes recover without changing
the committed rank prefix. The journal retains 4,399,104 capacity bytes and
1,691,648 allocated bytes. A fresh complete workflow uses 24 journals totaling
108,138,496 capacity bytes / 40,353,792 allocated bytes. Both its pack and the
separate recovery pack match the earlier reference.

The full workflow's 69.713-second observation ran alongside validation tests;
it is not an isolated performance or worker-scaling measurement. These warm
small-data observations do not change the unknown native full-board count or
establish a months-long ETA. Mutable sharding, distributed dispatch, safe
retirement, scalable coverage and stronger general play remain incomplete.
Commands, stop/resume evidence and digests are in the
local measurement record. No full 5×5 solve
or enumeration was launched.

## Exact component ending search, 2026-10-24

The default [component solver](component-endings.md) adds exact paths/loops
with unopened short chains and competing captures. On 17 bounded 5×5 ending
positions, both versions prove every value at a 100,000-node cap; aggregate
visited nodes fall from 291,722 to 19,348. At a 1,000-node cap, proved positions
increase from two to ten. The broader paired arena shows no established
general playing-strength gain. These tests run sequentially without concurrent
test/compiler load; the local record
contains complete inputs/results and practical limits.

This optimizes in-memory playing/search leaves. It does not change the mutable
census, worker recurrence, verifier, persistent formats or full-space storage
bounds above. Its 27-bit component rank bound is not a native full-game state
count. Targeted ending rates cannot be extrapolated to a full 5×5 solve or a
months-long ETA. No full solve or enumeration was launched.

## Consumed worker artifact retirement, 2026-10-24

Opt-in [job retirement](job-retirement.md) removes fully ingested worker inputs
and results as the local coordinator proceeds. Durable source receipts/cursors
authorize each operation; path/header/file-bound markers make interrupted
unlinks resumable. The census, source scores and receipts, preparation journals,
manifests/listings and immutable catalogs/parts remain. Independent final
verification and epoch-based score recovery still operate after transport
payloads are removed.

Both bounded rooted 3×3 profiles verify 53,559 rows and publish the same
365,981-byte reference pack. Retained input/result file lengths fall from
104,176,367 bytes in 48 files to zero, with 24 recovery markers totaling 20,880
bytes. Sampled peak sealed-input/result file lengths fall from 104,176,367 to
6,910,884 bytes. Whole-workspace logical storage is 215,730,695 versus
111,575,836 bytes, including retained source/journals/dependencies. Timings are
53.420 versus 54.608 seconds; neither scaling nor a speedup is established.
Sampled peaks exclude active preparation files and are not strict space bounds.

Consequently, the earlier conditional `9*N` / approximately 740 TB rank-and-score
payload scenario describes cumulative production with retirement enabled.
It is not an unavoidable retained transport footprint. Peak working storage
still depends on the unconsumed sealed prefix, active preparation files, worker
window, result-database page/spare capacity, source index and retained immutable
generations. No complete native 5×5 count or measured production storage bound
follows from deleting consumed files. Preparation's artifact cap remains a
cumulative emitted-byte limit; retirement does not reset it or other work caps.

Source-data retirement, unused-generation collection, mutable sharding and
distributed coordination remained unfinished at that milestone. The local measurement record
keeps bounded small-board comparisons and reference-pack checks. No full 5×5
solve or enumeration was launched.

## Mutable graph shards, 2026-10-25

The [new serial backend](mutable-shards.md) partitions the physical census and
scores by edge layer and fixed hash prefix. Its durable cross-file redo journal
holds the global cursor until every target is acknowledged. Aggregate database
cache, cached shard handles, journal bytes, per-shard rows and individual file
growth are bounded separately. Final independent verification gates exact reads.
Its [direct publication adapter](mutable-publication.md) now supplies standard
packs and shared catalogs. [Native worker integration](native-workers.md) now
connects packed preparation/ingestion and the local coordinator, with optional
consumed-transport retirement. Receipt/source cleanup and distributed operation
remain unfinished.

Packing the hash suffix and physical rank together gives at most 16 key/value
bytes per 5×5 graph with four hash-prefix bits, or 15 bytes with twelve/sixteen.
At the **conditional historical count**, those codec upper-payload scenarios are
1,315,017,308,064,544 bytes (1.32 PB) and 1,232,828,726,310,510 bytes (1.23 PB).
Tree/page metadata, spare file capacity, control journals, staging and copies
are additional. The native count is still unknown; splitting files and packing
keys do not change the normalized state space. These figures are not total
storage estimates or evidence for a months-long solve.

Fixed routing has no automatic split or uniform-distribution guarantee. A hot
shard must fit its configured row/file limits; raising a file cap cannot improve
locality or establish distributed throughput. The current file-per-route layout
also pays database header/spare capacity in every populated shard. This matters
especially for small tables and must be measured separately from record bytes.

With two prefix bits, a 33 MiB database cache and 32 cached shard handles, the
complete rooted 3×3 census/solve/verify finished across four bounded processes
in 65.032 seconds of summed wall time. It reproduced 53,559 rows, 2,132,706
committed actions and opening margin −3. Reopened verification took 15.671
seconds of work. Record keys/values total 636,114 bytes and occupied row tables
862,614 bytes, but the 85 data files plus control retain **258,207,744 bytes**
of capacity. This is substantially larger than the earlier 8,433,664-byte
single-file source. The new backend establishes a bounded sharded access and
recovery path; it does not establish a small-game speed or whole-file space win.

The 10,000-query value/move audit has zero mismatches and the same one explicit
coverage miss. A 33 MiB/32-handle attempt stopped after 1,824 queries at its
30-second cap; a subsequent 65 MiB/64-handle attempt completed. These are warm
small-file observations, not representative cache-miss or parallel-worker
rates. The local record preserves both
attempts and the exact configuration. They supply no full-board count or ETA
revision. No full 5×5 solve or census was launched.

## Direct publication from mutable shards, 2026-10-25

The [publication adapter](mutable-publication.md) now streams verified physical
representatives directly into the existing immutable formats. It quiesces the
source, rejects pending redo and stale epoch scores, and uses the same bounded
sorter and atomic catalog replacement as the single-file backend. No monolithic
solving-index copy is needed. Incremental scans begin above the inherited edge
bound and verify appended rows against the combined immutable catalog.

From the existing rooted 3×3 source, full export took 5.153 seconds of wall time
(4.909 seconds of work) and produced the byte-identical 365,981-byte reference
pack. Publication through layer 8 emitted 294 rows; extension reused those and
published all 53,559 rows in 5.197 seconds of wall time, ending with a
583,439-byte catalog/part set. Peak logical staging was 5,355,996 bytes for the
global sort and 37,642 for per-part extension. Configured source caches were
65 MiB with at most 64 open shard handles; peak process RSS was about 49.4 MB.

Full reopened verification and depth-zero exact search passed for both outputs.
Source progress/counters were unchanged; repeated full extension wrote no new
artifacts. The local record retains
commands, resources and byte checks. Output row/part formats and their earlier
conditional storage/staging bounds are unchanged. Native worker integration
followed this milestone. Source-data retirement, distributed coordination, the
native 5×5 count and representative large-slice rates remain unfinished. These
results therefore do not revise the conditional months-long scenario. No full
5×5 solve or census was launched.

## Workers with the native sharded source, 2026-10-25

[Native worker integration](native-workers.md) connects the shared resumable
packed preparer, existing independent workers and receipt-linked native redo.
Source scores, replay receipts and source progress commit together after all
affected shards acknowledge their writes. The local coordinator saves its source
backend and routing. The independent verifier still gates exact values; valid
transport checksums do not certify a worker's scores.

A bounded recovery check reused the existing rooted 3×3 census and an earlier
verified immutable snapshot in a new solve epoch. It prepared and recomputed all
53,559 rows, ingested them and independently verified opening margin −3 in
45.463 seconds of wall time. The resulting 365,981-byte pack is byte-identical
to the reference. Repeating the coordinator made no score progress. Workers and
ingestion each took 44 calls under 2,000-row per-call limits. Each layer fit one
volume, so configuring two workers does not demonstrate parallel speedup here.

The source retained 283,066,368 bytes after recomputation. Its separate 148-file
workspace retained 210,034,613 logical bytes (86,069,248 allocated), dominated by
preparation/result database capacity. That run retained all native transport;
the single-file backend's retirement figures cannot be assigned to it.
Source database caches were capped at 65 MiB with 64 cached shard handles.
The 49,184,768-byte peak RSS reported by `wait4` is not aggregate concurrent RSS
or a total memory cap. The local record
retains the commands, limits and raw reports.

This check reuses the census and lower inputs; it establishes native worker
integration and recovery, not a new state-count reduction, fresh publication
rate or full-board throughput. Receipt/preparation/source-data cleanup,
distributed coordination, large-slice calibration, scalable coverage and
stronger general play remain unfinished. The conditional 5×5 scenario is
unchanged. No full 5×5 census or solve was launched.

## Consumed transport cleanup with native shards, 2026-10-25

The native backend now uses the [shared retirement engine](job-retirement.md#native-sharded-source).
Authoritative current-epoch task/volume receipts authorize deletion; durable
markers resume interrupted unlinks. Source-directory paths are protected and
cleanup does not alter score or verification progress. The local native
coordinator accepts `--retire-jobs`; the default retains inputs/results.

An in-place sweep of the completed rooted 3×3 epoch-1 workspace removed 48
input/result files containing 101,964,527 logical bytes. After a separate
one-result unlink, the coordinator resumed the remaining 47 files in 1.560
seconds of wall time. Logical workspace files fell from 210,034,613 to
108,092,453 bytes, and their allocated bytes from 86,069,248 to 41,066,496.
The 24 retained markers use 21,840 logical bytes. The reused native source
separately retains 283,066,368 logical bytes; its progress/counters are unchanged.
The retained 365,981-byte proof matches the reference and passes independent
verification. Repeating the sweep removes nothing and computes no scores.

This is completed-workspace cleanup, not a fresh solve or peak-working-set
measurement. The retained preparation journals still use 107,692,032 logical
bytes, and receipts/source data/old immutable generations remain. Logical
removal does not guarantee the same filesystem free-space increase. The
local record keeps commands, limits,
inventories and the verification scope. No full-board state count, representative
large-data rate or revised 5×5 ETA follows from this check. No full 5×5 census
or solve was launched.

## Evidence needed before approving a full job

An [ideal-ending frontier diagnostic](census-frontiers.md) also cautions against
transferring playing-search gains to the persistent census. On complete rooted
3×3, a degree-two boundary saves one materialized row. A hypothetical separate
oracle that supplied every boundary value would omit 194/53,559 rows and
1,604/710,902 graph actions. Its boundary values come from the complete small
table; this is a count bound, not an independent oracle or a measured production
speedup. It supplies no full-board count or ETA revision.

The [dual-bound cache](dual-bounds.md) retains full-game lower and upper
constraints at the same 16/56-byte in-memory row capacities. A cold 2 MiB 3×3
proof at that milestone visited 8,491,289 nodes versus 11,377,741 with single-report replacement;
local repeat times are 0.612–0.614 versus 0.827–0.830 seconds. The mixed bounded
benchmark has a small timing cost, and paired games do not establish a general
strength gain. This changes in-memory search, not the persistent census,
recurrence, formats or storage bounds. These small-board rates do not revise a
full-board ETA. No full 5×5 solve or enumeration was launched.

Default [principal variation search](native-engine.md#principal-variation-search)
now reduces that proof to 5,088,368 nodes with the same 2 MiB cache and value
−3, about 40% fewer visits. It changes alpha–beta windows and re-searches
improving scouts; capture gains retain the extra turn. Mixed bounded 5×5
cases change little, and varied-opening playing holdouts remain inconclusive.
The local record separates these
in-memory observations from persistent enumeration. The normalized state count,
worker/verifier recurrence, disk formats and conditional storage estimates are
unchanged. This supplies no representative full-board throughput or revised ETA.

The [corner-symmetry milestone](corner-symmetry.md) accelerates default
in-memory search. A cold 2 MiB search proves the 3×3 opening at 11,377,741
nodes / 0.797 seconds locally; the same search without folding remains unproved
at 100 million nodes. This is a small-board observation, not a full-board rate.
The permutation-only counter derives 45,598,947,963,574,272 raw 5×5 orbits under
D4 plus local corner swaps without enumerating states. That is not a native
capture-prefix/general-graph census: persistent graph identities already merge
these swaps, so existing full-solve storage bounds and ETA uncertainty are
unchanged. No full 5×5 solve or enumeration was launched.

The [frontier-search experiments](frontier-search.md) add optional
tactical extensions and center ordering, with independent small-position
checks and broader paired-game measurements. They leave the default player
and persistent recurrence/formats unchanged. Their bounded playing rates and
44-node junction proof do not revise any full-solve count, footprint or ETA
above. General playing strength remains an incomplete requirement.

The full objective is still unfulfilled. A realistic launch plan requires:

1. A counted full-board reduced space and scalable index, extending the verified
   graph identity with further strategic reductions if necessary.
2. Independent comparisons of the reduced recurrence, including handouts and
   dependency ordering, against unreduced games and recovered Shark behavior.
3. Packed/sharded storage and restart metadata that avoid billions of small files.
4. Bounded calibration of representative reduced slices, including disk traffic,
   cache misses, worker scaling, and a verification pass.
5. A revised storage/time estimate from those measurements and a reproducible
   small-board full solve through the same production pipeline.

No large job, remote worker, paid infrastructure, or long-running process was
started as part of this estimate.

## Completed preparation metadata, 2026-10-25

Completed stream preparation now retains a checked 1,040-byte metadata file
in place of its redb journal. The coordinator uses one package per edge layer
in a solve epoch. With at most 61 layers on 5×5, these completed checkpoint
payloads total at most 63,440 bytes per epoch. Extra direct packages add metadata.
Manifests, listings, active journals, abandoned staging, epoch history and
source/worker/immutable data are additional. This is a metadata bound rather
than a reduced game count or full storage estimate.

The [completed-checkpoint measurement](completed-preparation.md) migrates the
24 old 3×3 journals from 107,692,032 to 24,960 logical bytes; all native source
files and the reference pack retain identical hashes. Replays perform zero
graph work. A fresh 3×3 census/worker/verify/retirement workflow completes in
106.679 wall seconds locally, uses the same compact checkpoint total and
exports the byte-identical reference pack. It includes a new census and cannot
be compared directly with the earlier reused-census worker timing. No full
5×5 count, quotient size, per-row payload or months-long ETA is revised.

The [calibrated root-ordering modes](root-ordering.md) are optional in-memory
playing/analysis tools. They keep neutral horizons and consume the normal
node budget. Fine ordering helps the tested fixed-node games but increases
the cold 3×3 proof from 5,088,368 to 5,545,597 visits. Both modes retain value −3
and an independently checked action. No persistent graph quotient, census,
worker/verifier recurrence, row payload or full-solve ETA changes.

[Proved all-box cutoffs](material-bounds.md) also apply only to the in-memory
alpha–beta/component search. They use the physical maximum remaining margin
to close a proof once a winning move reaches it. Savings in that search do not
change persistent enumeration or worker costs, so the full-board storage and
runtime scenarios above retain their existing uncertainty.
