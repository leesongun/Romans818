# Scope and completion evidence

The project goal is a **strong usable engine with a feasible, reproducible path
to solving the complete 5×5 game given sufficient compute and storage**. A
months-long solve must be estimated, not launched during development.

The previous implementation turn was progress: it replaced the scratchpad with
a native rules/search engine and verified it against independent references.
The persistent-analysis turn adds a tested, resumable exact tablebase backend and
quantified full-solve estimates. Neither milestone proves the full goal complete.
The graph-reduction milestone adds a modern strings-and-coins identity, direct
quotient enumeration, portable exact values/actions, and exhaustive small-board
validation. This also remains progress toward the goal.
The capture-control milestone adds a default exact opened-ending oracle and
a bounded paired-game arena. Structural and Monte Carlo playing experiments
have not established strong general play and remain outside the CLI default.
The prefix-normalization milestone adds a default physical capture kernel,
score-aware persistent graph normalization, and complete audited lookup coverage
for all 16,777,216 3×3 edge masks in a 623,404-byte table. It is further progress;
the production external pipeline and strong general player remain unfinished.
The disk-index milestone adds a transactional graph frontier, exact solver,
checkpointed verification, and cached search leaves. A 1 MiB-cache run reproduced
the full rooted 3×3 proof in 10.478 seconds; a reopened verification pass peaked
at 8.75 MB resident memory. This fills the external-memory index/checkpoint gap
at small scale, but does not establish a practical complete 5×5 pipeline.
The immutable-pack milestone compresses the rooted 3×3 result to 365,981 bytes
with a disk index and bounded compact-key caches. Concurrent-reader and
unfinished-source prefix tests pass. Lower-layer publication is available;
distributed tasks and physical sharding remained the next work at that milestone.
The full pack verifies in 1.911 seconds locally with 3.41 MB peak process RSS;
the same 10,000-query comparison has no mismatched values or actions. The one
missing query remains an explicit coverage gap, not an estimated table value.
The compact mutable-index milestone retains colex-ranked physical graph
representatives. Full reconstructed canonical identities resolve hash collisions;
even zero-bit diagnostic hashes preserve all tested scores and moves. Exact
2×2 comparisons, small 5×5 tails, crash recovery, phase resumes, duplicate-row
and false-score tests pass. The record payload is at most 18 bytes per 5×5
graph before database overhead, replacing the reference backend's 53 bytes.
The rooted 3×3 result uses 693,621 key/value bytes and 1,627,736 occupied table
bytes, respectively 75.6% and 51.7% below the reference. Its full pipeline took
14.795 seconds. The final closed file retains 8,433,664 bytes of capacity, so
record/page savings must not be presented as equivalent file-size savings.
The compact-index publication milestone now exports that backend directly into
the existing immutable pack format. Validation uses one source snapshot; an
online external sort bounds memory, live files, open inputs and logical staging
space. Full and solved-prefix packs are byte-identical to the reference backend
for the same records/configuration. Independent small-game values/actions,
scratch failures, corrupt runs, cancellation, and concurrent readers are tested.
The rooted 3×3 export took 3.767 seconds with 5.36 MB peak logical staging and
7.57 MB process RSS. Its 365,981 output bytes match the earlier pack exactly;
reopened full verification took 1.939 seconds. That milestone's debug and release suites
passed 109 tests. The fixed 50-byte sort rows still make a single global export
expensive at historical scale; the [estimate](solve-estimate.md) records that
staging constraint explicitly.
The physical-publication milestone adds [immutable shards](sharded-packs.md)
with a globally verified paged catalog, atomic generation publication, per-part
external sorting, and independent cache and file-handle limits. Rooted 3×3
publication uses 37,642 transient bytes versus the global sort's 5,355,996.
It publishes 583,439 bytes across 293 parts; full reopened verification takes
2.294 seconds with a 1 MiB cache and one open part file. A 10,000-query
comparison finds no value/action mismatches and retains the source's one known
coverage gap. Independent 2×2 checks, replay/corruption and false-score tests,
quota failures, partial sources and concurrent readers pass. That milestone's
debug and release suites passed 119 tests with clean formatting and Clippy.
The worker milestone adds [portable layer jobs](graph-workers.md), independent
solver processes reading lower shards, ordered transactional ingestion and
durable replay receipts. A bounded local coordinator completes 2×2 and resumes
a 3×3 run after its 60-second deadline, then verifies all 53,559 rows. Its pack
is byte-identical to the prior verified reference. The 84.53-second combined
workflow includes serial publication/setup costs and is slower than the prior
14.795-second serial whole cycle; it does not establish scalable throughput.
That milestone's debug and release suites passed 127 tests with clean formatting
and Clippy. The [incremental-publication milestone](incremental-shards.md) now
reuses old part bytes through per-descriptor generation references. It verifies
new layers against the union before atomic publication, keeps older readers
valid, and supports no-op retries. The rooted 3×3 worker flow took 35.466 seconds;
final publication reused 53,558 rows and wrote one new row in 0.0199 seconds.
Full union verification took 2.230 seconds, and its separately exported pack is
byte-identical to the reference. No full 5×5 solve or enumeration was launched.
That milestone's debug and release suites passed 132 tests, including shared-generation
readers, failure cleanup and new-layer union verification. Clippy and formatting
checks pass.
The [worker-recovery milestone](worker-recovery.md) adds explicit score
recomputation without repeating the census. Durable solve epochs fence earlier
jobs and receipts; a committed verifier prefix can be retained, and stale
mutable scores cannot enter published packs/catalogs. An optional earlier
immutable snapshot supplies only lower child scores, allowing late recovery
without copying the large prefix again. On rooted 3×3, recovery retained 53,504
verified rows and recomputed/verified the remaining 55 through 23 jobs in 1.120
seconds, with no new catalog or part files. Native recovery took 0.033 seconds
for exactly 110 graph operations. Full export revalidated every row and produced
the same reference pack bytes. That milestone's debug and release suites passed 137 tests,
including real false-worker repair, stale completed receipts, multiple epochs,
publication fences and coordinator recovery. Clippy and formatting checks pass.
The [packed-task milestone](packed-jobs.md) directly streams bounded input
volumes and keeps a transactional result database per volume. Workers checkpoint
within tasks; source task/volume receipts resume without rereading committed
payload prefixes. The runner recognizes both layouts and now defaults to packed
volumes. Rooted 3×3 uses 48 input/result files for 293 logical tasks, compared
with 586 individual files, and produces the same reference pack. Its 37.403-second
workflow does not show a speedup over the prior 35.466 seconds; small result
databases also retain substantial page/spare capacity. A separate 6,157-row
coarse task resumes worker and ingestion at row 4,090 across score-chunk
boundaries, then yields another byte-identical complete pack. Tests include
unclean worker exit, false CRC-repaired results, both normalization policies,
forced collisions, epoch fences and repeated coordinator quota stops.
That milestone's debug and release workspace suites passed 142 tests. Clippy, formatting
and Python syntax checks pass. No full 5×5 solve or enumeration was launched.
The [preparation milestone](preparation.md) checkpoints input ranks, current
task CRCs and index copies without changing task cuts at quota boundaries.
Its source/census/epoch anchor permits ingestion through only its sealed prefix.
Crash recovery restores the mutable task header, truncates uncommitted tails,
and adopts synced renames without duplicate publication. In a 6,157-row rooted
3×3 layer, seven preparation calls preserve all rows and deliver two of three
volumes before the layer is complete. Preparation command times sum to 1.902
seconds. Complete native continuation and a separate complete coordinator run
both produce the earlier reference pack bytes. The full workflow's 69.713-second
observation includes concurrent validation load; no throughput improvement is
claimed. Journal file capacity/page overhead is additional and measured
separately. That milestone's debug and release suites pass 147 tests, with Clippy,
formatting and Python syntax checks passing.
The [component-ending milestone](component-endings.md) adds a lossless
path/loop multiset search that includes short unopened chains, competing
captures and every distinct handout cut. Injective component keys share the
existing bounded table; abstract search obeys the same work limits. On 17
bounded 5×5 endings, aggregate nodes fall from 291,722 to 19,348 while both
versions prove all values at a 100,000-node cap. At 1,000 nodes, proofs increase
from two to ten. Broader paired games finish 32/32 at fixed nodes and 33/31
under time caps, with no established general strength gain. The persistent
census/worker/verification space and full-solve estimates are unchanged.
That milestone's debug and release workspace suites pass 154 tests; Clippy and
formatting checks pass. The original Java reference digest is unchanged.
The [frontier-search milestone](frontier-search.md) adds opt-in tactical
extensions through captures and positions with no safe move, retaining every
legal handout and sacrifice. The main and remaining tactical depths are
distinguished in cache entries. A nine-edge, seven-box junction ending proves
+3 with `CF` at explicit depth zero in 44 nodes; all 512 subpositions agree
with independent full-score minimax. Optional center-first ordering also has
independent full 2×2 value/action checks. Larger paired comparisons do not
justify a new default: two-ply extensions have mixed results, and center
ordering loses its larger timed set 52/76. The
local record retains 768 bounded games
across reused paired starts and development variants. That milestone's debug/release
workspace suites pass 160 tests; Clippy and formatting checks pass. The default
player, persistent formats and full-solve storage/compute estimates remain
unchanged. This extends analysis and rejects unsupported strength claims;
strong general play remains unestablished.
The [corner-symmetry milestone](corner-symmetry.md) adds default exact folding
of external corner-edge labels and duplicate-cut pruning. Cached best moves
are recovered through both board and corner transforms. A cold 2 MiB search
now proves the 3×3 opening as −3 with `AB` at 11,377,741 nodes / 0.797 seconds
locally; the same configuration without corner folding remains unproved at
100 million nodes. Separate probes of the prior verified pack confirm the
root and selected child's values. Additional 128-game sets finish 64/64 at
fixed nodes and 64/64 under time caps, with no general strength gain established.
The default addition is an exact solving improvement. An independent
permutation-cycle calculation matches exhaustive 2×2 key counts (570 D4
orbits versus 213 with corners) and derives raw-mask counts through 5×5
without enumerating positions. These are not native reduced graph counts;
persistent graph identities already merge the corner swaps. That milestone's debug
and release workspace suites pass 166 tests, with Clippy, formatting and
Python syntax checks passing. The original Java reference digest is unchanged.
The [dual-bound milestone](dual-bounds.md) now retains intersecting full-game
lower and upper cache bounds, including the lower-bound move witness. It joins
only proved reports on the same complete key; heuristic horizons keep their
previous replacement behavior. Geometric/component and topology rows remain
16 and 56 bytes, so cache capacity is unchanged. Cold 3×3 proofs fall from
11,377,741 to 8,491,289 nodes with a fresh 2 MiB cache, with the same exact
−3 value and optimal `AB` opening. The mixed benchmark proves the same number
of cases with a small timing cost. Additional 128-game sets finish 64/64 at
fixed nodes and 66/62 under time caps; general strength remains unestablished.
Independent full-score minimax checks every 2×2 mask and both players with
joining enabled, including optimal moves, tiny caches, topology keys and
resource-limited proof claims. Contradiction, provenance and witness tests
cover the bound intersection itself. The policy is now enabled by default;
`--no-dual-bounds` retains single-report replacement for comparisons. Persistent
formats, full-board census size and full-solve storage/ETA estimates are
unchanged. That milestone's debug and release workspace suites pass 174 tests; Clippy
and formatting checks pass. The original Java reference digest is unchanged.
No full 5×5 solve or enumeration was launched.
The [worker-artifact retirement milestone](job-retirement.md) adds opt-in
removal of fully ingested input/result files as the local coordinator proceeds.
Durable source receipts/cursors, current identity and solve epoch authorize
cleanup; synced markers bind headers, paths and file fingerprints before either
unlink. Separate-process retries finish interrupted removal, and streaming
preparation continues after consumed sealed volumes are gone. The census,
scores, receipts, preparation journals and immutable dependencies remain.
Independent verification still rejects false worker scores after transport
retirement, and recovery regenerates jobs from the census in a new epoch.
Both bounded rooted 3×3 profiles verify all 53,559 rows and publish the same
365,981-byte reference pack. Sampled peak transport file lengths fall from
104.2 MB to 6.9 MB, while whole-workspace logical bytes fall from 215.7 MB to
111.6 MB. The slightly longer retirement run does not establish a speed gain.
This reduces retained transport storage; it does not establish a native
full-board census, solving-index footprint, distributed leases or general
playing strength. Source-data retirement and unused-generation collection
remain unfinished.
That milestone's debug and release workspace suites pass 178 tests; Clippy, formatting
and Python syntax checks pass. Resource-constrained retries and their original
disk-space errors are retained in the measurement record. The original Java
reference digest is unchanged. No full 5×5 solve or enumeration was launched.
The [ideal-frontier diagnostic](census-frontiers.md) measures a proposed census
reduction before changing persistent semantics. Given boundary scores from the
complete small solve, stopping at all degree-two components removes one
materialized row from rooted 3×3. Omitting those boundary rows through a
hypothetical independent oracle removes only 194/53,559 rows (0.36%) and
1,604/710,902 graph actions (0.23%). The larger relative 2×2 benefit does not
transfer to 3×3. No new persistent oracle, format or full-board estimate is
introduced; stronger reductions and mutable sharding remained necessary work.
The [mutable-shard backend](mutable-shards.md) now splits the physical census,
scores and verification across files. A durable redo journal fences partial
cross-file batches; aggregate caches, open shard handles, journal bytes,
per-shard rows and file growth have separate caps. Exact probes and analysis
require completed verification, including after score-epoch recovery. Packed
hash-suffix/rank keys lower the default 5×5 record-payload upper bound to
16 bytes, excluding database overhead. At that milestone, worker preparation,
ingestion and coordinator source adapters remained unfinished.
Its complete rooted 3×3 calibration reproduces 53,559 rows and margin −3 across
four bounded processes in 65.032 seconds of summed command wall time. Reopened
verification and the 10,000-query value/move comparison pass, retaining the one
known coverage miss. The 636,114 key/value bytes sit in a 258,207,744-byte
directory of 85 data shards plus control; small-file capacity and timing are
costs rather than demonstrated improvements. The local measurement record
also retains a timed-out 32-handle audit and its successful 64-handle successor.
That milestone's validation covered 187 tests in debug/release plus Clippy and formatting; the
record retains earlier debug deadline failures and their test-only adjustment.
The [publication adapter](mutable-publication.md) now streams ordinary packs and
incremental catalogs directly from mutable shards. It quiesces source writes,
rejects pending/stale scores, revalidates fresh exports and verifies appended
rows against their immutable union. Shared sorting/atomic replacement machinery
serves both physical-index backends. Source and output partition widths can
differ; no monolithic solving-index copy is required. This supplies shared
worker inputs; native job preparation/ingestion and coordinator state were the
next integration requirements at that milestone.
That publication milestone passed 194 release tests and 48 affected debug checks,
plus Clippy and formatting. From the existing rooted 3×3 source, publication
reproduces the reference 365,981-byte pack in 5.153 seconds of command wall
time. Incremental catalog publication reuses 294 lower rows and reaches all
53,559 in 5.197 seconds, with 37,642 bytes peak staging. Full reopened
verification passes for both artifacts, source progress is unchanged, and
zero-work repetition writes nothing. The local publication record
retains limits, commands, source hashes and the exact validation scope. These
small-source measurements do not establish full-board throughput or a new ETA.
The [native worker integration](native-workers.md) now shares the checkpointed
packed preparer, consumes independent worker results and publishes replay
receipts atomically with source progress through linked redo. Pending or stale
data cannot publish; ingestion still requires final independent verification.
The local coordinator saves its source backend/routing and resumes native work
caps. That integration milestone retained all native transport files.
A bounded new-epoch recovery check recomputed all 53,559 rooted 3×3 scores
through workers in 45.463 seconds, including independent source verification.
The proof pack is byte-identical to the reference and the opening remains −3;
repeating the coordinator writes no scores. Earlier verified lower inputs were
explicitly reused. Each layer fit one volume, so this does not establish parallel
speedup or a full-board rate. The workspace retained 210,034,613 logical bytes
plus the reused native source, emphasizing the cleanup work at that milestone.
The local record retains limits,
resource observations and validation scope. That integration passed 201 release
tests and 38 focused debug checks; the record retains an initial CLI debug step-deadline failure
and its test-only adjustment.
The native source now shares the [consumed-transport retirement](job-retirement.md#native-sharded-source)
engine. Its receipt adapter rechecks committed task/volume progress and the solve
epoch, while the source gate covers marker publication and deletion. Input,
result and marker paths inside the native source directory are rejected.
`--retire-jobs` now works with the native coordinator; direct task and volume
commands use the same dry-run, zero/one-unlink checkpoints and retry rules.
Cleanup leaves source scores, counters and verification state unchanged.
An in-place sweep of the completed rooted 3×3 workspace resumed after one
result-file unlink and removed 48 input/result files totaling 101,964,527 logical
bytes. Workspace logical files fell from 210,034,613 to 108,092,453 bytes;
107,692,032 bytes are retained preparation journals. The source and its
byte-identical proof are preserved, and a repeat performs zero cleanup/score
work. The local native cleanup record
retains the limits and exact validation scope.
All 206 workspace release tests and 11 focused debug checks pass for this
adapter, with Clippy/formatting and the unchanged Java reference digest.
This remains progress: receipt/preparation cleanup, distributed
coordination, automatic fault handling, a counted native
full-board space, and strong general play remain unfinished.

Default [principal variation search](native-engine.md#principal-variation-search)
now scouts later moves with a narrow window and re-searches improvements before
accepting an interior value. Capture gains shift the window without changing
the mover. Every legal choice remains available and estimates stay unproved.
With a fresh 2 MiB cache, the cold 3×3 opening proof drops from 8,491,289 to
5,088,368 nodes, still −3. A modern equal-profile arena control splits 16/16;
640 varied-opening holdout games give modest, inconclusive playing results.
The higher-budget empty-board runs repeat one position and are reported
separately. The local record keeps
the evidence distinct from the persistent full-solve estimate. General strength
and native full-board feasibility remain unfinished.
All 211 workspace release tests, the complete 87-test debug engine suite and
11 debug CLI command cases pass, with Clippy and formatting. Final default/on-off
3×3 proof values and recommended moves agree with the independent reference pack.

The [calibrated-evaluation experiment](linear-evaluation.md) now learns a cheap
local graph estimate from verified 3×3 values with graph-separated data splits.
It reduces test prediction error but loses the 640 varied-opening 5×5 holdout
games at both fixed-node and timed budgets. The default remains neutral.
The bounded trainer, frozen model, exact-value/proof regressions and retained
negative evidence improve the research workflow; they do not establish stronger
general play or reduce full-solve costs.
All 90 engine release tests and seven focused debug tests pass for this change,
with workspace Clippy/formatting and a reproduced calibration. The original
Java source and independent reference pack retain their previous digests.

Completed preparation now replaces each finished journal with a checked
[1,040-byte checkpoint](completed-preparation.md), preserving the complete
context, counters and source/epoch/cursor fences. Migrating the existing 24
rooted 3×3 journals reduces logical capacity from 107,692,032 to 24,960 bytes;
every source file, manifest, listing, progress record, retirement marker and
proof retains its prior hash. Replays perform no graph work. A fresh native
3×3 census/worker/ingestion/verification/retirement workflow also retains only
24,960 checkpoint bytes and reproduces the reference pack. This is progress on
working metadata; receipt/source-data and unused-generation cleanup, scalable
coordination, native full-board calibration and general playing strength remain.
All 218 workspace release tests and four focused debug recovery tests pass on
the final implementation, with Clippy and formatting. Completed replay also
syncs its directory to cover interruption after the replacement rename.

[Calibrated root ordering](root-ordering.md) now provides optional rounded
and fine hints through the library, analysis CLI and interactive hints. The
model is used only for move order, with predictions counted in the node budget.
Fine mode improves its 320 fixed-node holdout games (194/126), but timed and
empty-board results depend on mode/budget, so natural remains the default.
Both modes preserve the exact 3×3 value/action; fine increases cold proof work.
These options do not establish general competitive play or change persistent
census, storage or full-solve estimates.
All 94 engine and 12 CLI command release tests and five focused debug tests
pass for the final modes, with Clippy and formatting. Both archived fixed-node
pilot sets reproduce exactly through the final shared interface.

Default [proved all-box cutoffs](material-bounds.md) now certify a value once
a proved improving move reaches the physical maximum remaining margin. Cached
lower bounds require a winning witness; heuristic and upper-only reports cannot
trigger the shortcut. The cold 3×3 proof falls modestly from 5,088,368 to
5,060,556 visits at 2 MiB, retaining −3 and independently checked `AB`. A shallow
six-box ladder changes from an estimate in nine visits to a proof in three.
All 230 workspace release tests and 16 focused debug checks pass, with Clippy
and formatting. Varied-opening games split 96/96 at fixed nodes and 97/95 with
time caps, with near-zero mean margins. This is an exact-search improvement;
general strength and the persistent full-board feasibility work remain open.

| Requirement | Current evidence | Status |
| --- | --- | --- |
| Correct 5×5 gameplay and encoding | Java differential traces, all notation conversions, independent rules checks | Established for tested behavior |
| Usable playing/analysis interface | Terminal play, hints, records, resource limits, JSON, CLI integration tests | Implemented |
| Strong general opening/midgame play | Neutral default plus opened-ending proofs, exact prefixes, component search, corner symmetry and proved dual bounds; solving improves, but paired games do not establish general strength | Incomplete |
| Bounded in-memory exact solving | Every 2×2 state vs independent full-score minimax; PVS and proved all-box cutoffs use 5,060,556 nodes for the cold 3×3 opening proof at 2 MiB; joined bounds preserve proof provenance and optimal moves across combined symmetries | Verified at small scale |
| Persistent exact results | Raw/portable tables, full-key and physical-representative transactional indexes, serial mutable shards, compact cached packs/shards and solved-prefix publication | Implemented at small scale |
| Correct tablebase recurrence and restart behavior | Every 2×2 state and both players vs independent minimax; all 3×3 masks have verified-table coverage after repair; 5×5 tiny tails, corruption, worker, resume tests | Verified at small scale |
| Practical full 5×5 state space | Exact prefixes reduce 2×2 to 94 cores; repaired 3×3 coverage uses 53,604 cores; full-board count and further reductions remain unmeasured | Incomplete |
| Production full-solve storage/scheduler | Compact indexes, mutable shards with native workers and consumed-transport retirement, shared immutable generations, packed volumes, resumable preparation, process workers, within-task checkpoints, transactional ingestion and fenced score recovery and compact completed preparation work; receipt/source/unused-generation and abandoned-staging cleanup, distributed coordination, automatic fault handling and scalable coverage remain | Incomplete |
| Compute and storage estimate | Exact raw counts, bounded native calibration, explicitly conditional historical-scale scenario | Baseline established; compressed estimate pending |
| No full solve started | Only small tests/calibration and pure plans were run | Respected |

The next substantial work is receipt/source-data, abandoned-staging and unused-generation cleanup, and
production coordination/recovery, strategic value
reductions, and stronger frontier evaluation. Graph files have a distinct
versioned format; they do not reinterpret raw-colex files. Reductions that
remove captures or alter chain control need explicit score/control effects and
independent verification, rather than unconditional greedy capture elimination.
The opened-ending oracle is complemented by a separately checked prefix
normalizer with explicit score offsets. A complete normalized root DAG proves
its opening but need not cover every raw position. The
[coverage audit](capture-normalization.md) found and repaired that gap on 3×3;
the analogous scalable full-board coverage path remains unfinished.
[Playing-strength evidence](playing-strength.md) records the
current experiments and their practical limits.
The [disk pipeline](graph-store.md) has no complete-space RAM allocation. Its
full-key reference uses 53-byte key/value records; the
[compact mutable index](position-store.md) replaces them with hash buckets,
physical ranks, and score bytes. Its worst-case 18-byte record payload gives a
1.48 PB upper payload scenario at the conditional historical count, before tree
overhead. The newer sharded key codec lowers this to at most 16 bytes and a
conditional 1.32 PB payload at that same count; individual database-file
capacity and metadata remain additional.
Packs reduce published storage, but the solving index is retained and the 3×3
compression ratio cannot establish a full-board footprint. Database file
capacity, occupied pages, and record bytes are separate measurements.

Graph relabeling now covers many nongeometric equivalences while preserving
every capture/handout option. It does not cancel strategically neutral subgames
or identify every pair of value-equivalent nonisomorphic graphs. The Java core
map, corner-pair reductions, boundary-conditioned side maps, and cross-region
capture propagation remain useful starting points. Any stronger normalizer and
its recurrence need to be verified together.

Completion remains unproven until the strong playing engine and production
full-solve path are implemented and verified. Passing small-table tests is
evidence for a foundation, not evidence that those remaining requirements are met.
