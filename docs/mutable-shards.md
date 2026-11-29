# Mutable graph shards

`ShardedPositionStore` runs the normalized physical-representative census,
bottom-up solve and independent Bellman verification across separate mutable
databases. It retains full graph comparisons when resolving hash collisions.
The original single-file `PositionStore` and its worker workflow remain usable.
The new backend provides a serial pipeline, exact search leaves and
[direct immutable publication](mutable-publication.md). [Native packed workers](native-workers.md)
now prepare and ingest through the local coordinator, with optional
[consumed-transport retirement](job-retirement.md#native-sharded-source).

## Build, resume and query

These commands build only a small 2×2 proof:

```sh
./target/release/shark tablebase build-mutable-shards .build/mutable2 \
  --size 2 --partition-bits 2 --cache-mb 5 --open-shards 4 --json
./target/release/shark tablebase status-mutable-shards .build/mutable2 --json
# Repeat build until complete; all work/time/state/file limits still apply.
./target/release/shark tablebase build-mutable-shards .build/mutable2 \
  --cache-mb 5 --open-shards 4 --json
./target/release/shark tablebase probe-mutable-shards .build/mutable2 --json
./target/release/shark analyze --size 2 --mutable-shards .build/mutable2 \
  --tb-cache-mb 5 --shard-open-parts 4 --depth 0 --nodes 1 --tt-mb 0 --json
```

New sources default to 2×2, capture-prefix normalization and four hash-prefix
bits. Size, root, normalization and routing are immutable; explicit mismatches
on resume fail. A probe defaults to the saved root; `--size` and `--drawn` can
select another physical embedding. Source creation uses a private temporary
directory and publishes it after syncing. One process owns the control database.

`--cache-mb` is an aggregate redb cache budget, split equally between the control
database and each possible open data shard. Each allocation needs at least
1 MiB. `--open-shards` caps cached shard database handles at 1–64; the control
handle and brief filesystem operations are additional. Planning buffers and
process/OS memory are additional to the database caches. A batch holds at most
4,096 source rows and 65,536 distinct requested child identities; it never
loads a whole layer or the complete graph DAG.

Work, transition, source-row, batch, journal, per-shard row and cooperative time
limits are separate. `--apply-shards 0` saves a prepared cross-file batch without
applying it. A later call can finish its redo targets without new graph work.
Incomplete work returns a nonzero exit status and retains its checkpoint.

`--shard-mb` and `--control-mb` are hard ceilings on individual database-file
lengths. A redb storage wrapper rejects writes and growth beyond the ceiling
before forwarding them to the filesystem. After a cap error, reopen with a
larger cap and resume. Capacity retained by redb is included in these limits.
This is not an aggregate filesystem-space quota or a disk-space reservation.
Creation reservations preserve source ownership across a failed first shard
initialization; arbitrary corrupt/partially written database files still require
repair rather than being silently removed.

## Routing and records

The directory contains `control.r818db` and files named
`parts/EE/PPPP.r818ms`, where `EE` is the remaining-edge layer and `PPPP` is the
fixed hash prefix. Prefix width is 0–16 bits. There is no assumption that hashes
are uniformly distributed, automatic split, or automatic repartition. Choose
routing before starting a source; a hot shard stops at its configured row/file
limit. Empty routes do not create files.

A shard key combines the remaining hash suffix and a colex physical-state rank
as one big-endian bit field. The rank needs
`ceil(log2(C(board_edges, remaining_edges)))` bits, with zero bits for the two
singleton layers. A signed score byte follows as the redb value; 127 means
unsolved. The fixed layer and hash prefix live in the shard context rather than
every row. For 5×5, the maximum key/value payload is 16 bytes at the default
four prefix bits, or 15 bytes at twelve/sixteen bits. The original single-file
physical index has an 18-byte upper bound. These are record-format bounds,
excluding tree metadata, spare capacity, journals and copies.

The 184-byte immutable layout begins `R818MI01`, carries a key-codec tag of 1,
prefix width, source-generation identifier and the initial physical identity.
Each shard repeats that context plus its three-byte route. Current solve epochs
and raised labeling allowances live separately in the control metadata.
Cross-source/route substitution, nonzero key padding, invalid ranks, wrong
hashes and invalid score ranges/parity are rejected. Hashes only select
candidates: reconstructing and fully labeling the physical graph establishes
identity. Zero-bit diagnostic hashes exercise actual collisions.

## Cross-file commits and recovery

The control database is the publication authority. A batch records ordered
changes, exact before images, target revisions and CRCs in a durable redo
journal before any shard changes. Journal logical bytes are capped at 16 MiB,
including acknowledgement space; redb capacity/page overhead is additional.
Complete source parents are the unit of progress. A quota cannot publish half
of a parent's discovered dependencies.

Each target shard applies its whole batch in one immediate transaction. Its
revision records the batch sequence, row count and change receipt. A replay
recognizes a committed target whose control acknowledgement was lost and does
not insert its rows twice. The control acknowledgement and target cursor commit
together. Only after every target has an exact acknowledgement does one control
transaction update the catalog and global source cursor and remove the journal.
Opening a pending batch skips checks that would expect an already updated shard
to match the old catalog. Resumption rechecks its revision and before images.

Pending batches cannot supply exact probes. Full solving is followed by a
separate pass that checks reconstruction, normal form, duplicate identities,
dependency closure and each Bellman maximum. Only a completed verified source
can supply `--mutable-shards` search leaves. A lookup miss stays a coverage miss.
The status JSON's `control_file_bytes` measures only the control file, not the
directory's total storage.

`verify-mutable-shards` resumes verification or begins a new complete pass.
`restart-mutable-solving` increments the durable solve epoch without repeating
the census. `--from-verified` retains a committed verification prefix. Physically
present earlier scores cannot bypass the new solve cursor; final independent
verification is still required before exact reads.

## Evidence and limits

Tests compare every physical 2×2 position, both players and boundary score
allocations with independent full-score minimax, including the chosen move.
They also cover tiny 5×5 tails, forced hash collisions, one cached shard,
prepare-only and per-target resumes, cancelled/zero-time redo, a lost
acknowledgement after a shard commit, damaged journal payloads, a forged target
cursor, false scores and recovery, source substitution, and capped-file
transaction rollback. Command-line tests repeat completion, exact analysis and
score recovery through separate processes.

The complete rooted 3×3 calibration used two prefix bits, 33 MiB aggregate
database cache and at most 32 cached shard handles. Four bounded processes
completed 53,559 rows and 2,132,706 committed graph actions in 65.032 seconds
of summed command wall time (63.701 seconds of reported work), proving margin
−3. The first stopped with a pending journal, which the next process resumed.
Peak reported process RSS across these calls was 38,977,536 bytes; OS file
cache is additional. Reopened full verification took 15.671 seconds of work
with 43,892,736 bytes peak RSS.

| Closed rooted 3×3 source | Bytes |
| --- | ---: |
| Record keys and score values | 636,114 |
| Occupied row tables, including tree metadata | 862,614 |
| Allocated 4 KiB row-table pages, including fragmentation | 1,523,712 |
| Control file | 2,842,624 |
| 85 data files | 255,365,120 |
| Whole 86-file directory | 258,207,744 |

The largest data file was 3,964,928 bytes, well below the configured 64 MiB
per-file cap. These small shards retain much more header/spare capacity than
useful row data. The earlier single-file physical index had 693,621 key/value
bytes, 1,627,736 occupied row-table bytes and an 8,433,664-byte closed file.
The new layout reduces records and row-table space while increasing small-game
file capacity substantially. Its timing/configuration also does not show a
speed improvement over that earlier 14.795-second pipeline.

A 10,000-query comparison against the separately verified repaired table found
9,999 covered queries, the same one explicit root-DAG coverage miss, and no
incorrect values or moves. With 33 MiB/32 handles it reached 1,824 queries before
the 30-second cap. A subsequent 65 MiB/64-handle run completed all 10,000 in
17.157 seconds including setup (5.539 seconds querying). These sequential warm
runs demonstrate sensitivity to cache/file-handle choices; they are not a paired
large-data throughput benchmark. Depth-zero analysis recovered margin −3 and
move ED in one node with no search transposition table.

Commands, source hashes, quota stops, resources and the partial audit are in the
local measurement record. This is a
bounded small-game storage/recovery calibration, not a native full-board count
or a revised months-long ETA.

That storage milestone's validation covered 187 workspace tests in debug and release, with formatting
and Clippy checks. The record retains the earlier debug coordinator deadline
failures and the debug-only test deadline adjustment; work quotas and
correctness assertions remain unchanged.

This backend can publish shared inputs and use [packed preparation and native
ingestion](native-workers.md) through the local coordinator, with optional
consumed-transport retirement. It has no distributed leases,
automatic repartition, scalable arbitrary-position coverage audit, or automatic
media-corruption repair. The native full-board graph count and general playing
strength remain unestablished. No full 5×5 solve or census was launched.
