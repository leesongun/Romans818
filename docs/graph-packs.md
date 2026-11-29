# Compact immutable graph packs

The transactional graph stores are mutable solving indexes. A graph pack is a
separate immutable representation for cached analysis and shared worker inputs.
It stores exact compressed keys and one signed score byte per position; optimal
actions are recovered from child values. The index stays on disk, so opening a
large pack does not allocate an array of all keys or block boundaries.

## Export and use

```sh
mkdir -p .build
./target/release/shark tablebase build-store .build/small.r818db --size 2 --cache-mb 1
./target/release/shark tablebase pack-store .build/small.r818db \
  --output .build/small.r818gp --cache-mb 1
./target/release/shark tablebase verify-pack .build/small.r818gp --cache-mb 1
./target/release/shark tablebase probe-pack .build/small.r818gp --json
./target/release/shark analyze --size 2 --graph-pack .build/small.r818gp \
  --tb-cache-mb 1 --tt-mb 0 --nodes 1 --depth 0 --json

# Publish from the compact physical-representative index using external sorting.
./target/release/shark tablebase build-position-store .build/small-position.r818db --size 2
./target/release/shark tablebase pack-position-store .build/small-position.r818db \
  --output .build/small-position.r818gp --sort-mb 1 --scratch-mb 16 --merge-fan-in 2
```

The last command proves margin +2 in one node. `play --graph-pack FILE` uses the
same source, retained across hints and board changes. Select one of
`--graph-pack`, `--graph-shards`, `--graph-store`, `--position-store`, or `--reduced-table`; raw colex leaves can still
be combined with a graph source. Missing graph coverage falls back to search.
Malformed data is an error and cannot become an estimated or exact cache hit.

Export rechecks every selected canonical normal form, dependency, score, and
stored source action when present. It writes and reads back each encoded block before
discarding that block's buffers. A disk spool builds the block index. Only a
complete checked output is synced and atomically published. Work-limit or
validation failure preserves the preceding destination and removes the owned
staging directory. The source database is retained. Export itself is not yet
resumable; the database's solve/checkpoint pipeline is resumable.

Opening accepts the exporter's full-verification assertion, checks the header
and accessed index/data blocks, and checks a covered position's local recurrence.
It also checks the original source position when that position is covered.
It does not repeat the full mathematical verification of every unaccessed
record. `verify-pack` performs that complete check under explicit budgets.

## External sorting from the compact mutable index

`pack-position-store` reconstructs the physical representatives, fully labels
their graphs, resolves all hash collisions, and rechecks every selected normal
form, exact value and dependency. A single source snapshot covers this pass.
Its transaction can be released after validation, before final merging and pack
publication. The export leaves the source checkpoint and values unchanged.

The source is in edge/hash/rank order, so full identities must be sorted. The
exporter fills a bounded record buffer, writes a sorted run, and merges runs as
they are produced. Base-fan-in carries leave fewer than `F` pending runs at each
of at most 64 levels. Final merges consume the smallest remaining runs first.
No vector contains every key or every initial run. For fan-in `F`, at most
`64*(F-1)+2` sort files are live, and at most `F` input runs are open in a merge.
Output/index handles and the database are additional. A 1,000-singleton-run
stress test with fan-in two observes fewer than 20 live files.

The limits are explicit:

| Option | Default | Scope |
| --- | ---: | --- |
| `--sort-mb` | 4 MiB | Record vector, 1–1024 MiB through the CLI |
| `--scratch-mb` | 256 MiB | Logical bytes in all owned sort, pending-pack, and index-spool files |
| `--merge-fan-in` | 16 | Simultaneously open input runs, 2–64 |
| Existing state/work/action/time/cancel limits | Unchanged | Validation plus cooperative checks throughout sorting and publication |

The record buffer excludes the database cache, 8 KiB per merge input/output,
bounded run descriptors/heaps, pack block buffers and runtime overhead. Existing
source/destination files, filesystem metadata and allocation rounding are extra
disk space. Scratch reservations happen before extending files. The report
includes initial-run count, maximum merge depth, peak live files/open inputs,
actual record-buffer capacity, peak logical staging bytes and cumulative staging
writes. Work counts each semantically validated graph once; sort passes do not
pretend to be additional solved graphs.

Temporary runs use `R818SR01`: a 32-byte header and 50-byte full-key/score rows.
Counts, strict ordering and scores are checked while reading, and checksums bind
the header/payload to the source configuration, merge depth and file ordinal.
Every input run's final checksum is checked before a merged output is accepted
or a pack is published. These runs are staging files, not a supported tablebase
interchange format. The published bytes remain ordinary `R818GP02`, identical
to full-key export for the same configuration, records, and block size.

Full export requires complete source verification. `--max-remaining K` can
instead publish a closed solved prefix after census, including while higher
layers remain unsolved. An unsolved row, false score, duplicate identity,
corrupt run, resource stop, or cancellation aborts publication and removes owned
staging directories. Existing readers retain their preceding generation. Export
is not resumable; the source's solve/checkpoint pipeline remains resumable.

### Compact-index publication measurement, 2026-10-24

A bounded export of the existing 53,559-core rooted 3×3 index used a 1 MiB
record buffer, 1 MiB database cache, fan-in two and a 16 MiB logical scratch cap.
It revalidated 710,902 actions and produced the 365,981-byte / 105-block pack in
3.767 seconds. Three initial runs required maximum merge depth two, at most two
open input runs and three live sort files. Peak logical staging was 5,355,996
bytes; cumulative staging writes were 7,828,062 bytes. Process peak RSS was
7,569,408 bytes, which includes more than the record buffer and database cache.

The published file is byte-identical to the earlier full-key export, including
its configuration, records, block index and checksums. Reopened full verification
took 1.939 seconds with 3,522,560 bytes peak RSS. Native analysis recovered the
same −3 opening value and move ED in one depth-zero node. The
local measurement record retains
commands, resource counters and file digests. These are small warm-cache jobs;
they do not establish full-board state costs, I/O rates or worker scaling.

## Solved lower prefixes before the opening is solved

After census, the store solves from fewer edges to more. Its status reports
`solved_prefix_edges`: every enumerated row through that layer has a solved
value. A prefix export independently validates those values and their complete
lower dependencies, even while upper layers remain unsolved:

```sh
./target/release/shark tablebase status-store .build/job.r818db --json
./target/release/shark tablebase pack-store .build/job.r818db \
  --max-remaining 8 --output .build/through-8.r818gp \
  --max-work 100000 --max-transitions 2000000 --time-ms 10000
```

Choose the cutoff from the reported solved prefix and size the other budgets
for that prefix. An unsolved selected row aborts export; it is not filled with
a default score. The source must have completed census. Without
`--max-remaining`, full database verification must finish before export.

The prefix is closed because every move, including capture normalization,
strictly decreases remaining edges. It covers the lower part of the enumerated
root DAG, not every possible graph with that many edges. A pack records its
actual coin/edge maxima, which can differ from the original source position.
`source_root_covered` is explicit; `root_future_margin` is null when the source
position is not covered. Native analysis then remains an estimate unless search
or another exact kernel proves the position.

Different processes can hold and verify a pack concurrently without opening the
mutable database. They can continue using an older published file while a new
generation is renamed into place. This supplies shared lower-layer inputs for a
parallel solver. [Portable jobs](graph-workers.md) now supply local worker
execution, ordered result ingestion and layer barriers. Distributed dispatch
and phase coordination remain unfinished.

## Exact encoding and lookup

The current format is version 2, magic `R818GP02`:

| Region | Contents |
| --- | --- |
| 256-byte header | Source identity/policy, record/block counts, index offset, file length, block size, observed bounds, source-root coverage, covered verification root, CRC64 |
| Data blocks | Prefix-coded compact graph keys plus one signed value byte per record |
| On-disk index | One fixed 81-byte entry per data block |

The header preserves the source's `R818GX01` graph/score identity and labeling
budget. Unknown versions, flags, reserved bits, inconsistent lengths/counts,
or unsupported labeling budgets are rejected before large buffers are allocated.
The earlier development `R818GP01` layout is rejected rather than reinterpreted.

Disk records follow remaining-edge count and full graph-word order. Within a
block, each compact key stores a shared-prefix length, suffix length, suffix
bytes, then the signed score. The previous key resets at every block. Compact
keys retain every ground count and active adjacency bit; no fingerprint is used
as an identity. Reconstructed keys must be valid, sorted, and unique, with valid
score range/parity. Score bytes are future mover-relative margins, excluding
previously claimed boxes.

Each index entry stores the first complete key, payload offset/length, record
count, payload CRC64, and an index CRC64. Checksums include source identity and
block ordinal. A lookup binary-searches this fixed-stride index on disk, then
searches one cached block. Full verification also checks all block boundaries,
global ordering, source-root coverage, maxima, canonical irreducibility, closure,
and Bellman values. Checksums alone do not certify scores: a regression modifies
a valid score and recomputes all affected checksums, and recurrence checking
rejects it.

Cached blocks keep compact keys and scores, sorted locally by compact bytes for
exact binary search. This local cache order does not change the full-key order
used by the disk index. It avoids expanding small keys into 49-byte entries.
Separate bounded caches hold index pages, decoded index entries, and data blocks.
The library accepts 16 KiB–1 GiB, provided one block fits; CLI caches use whole
MiB. Cache payload accounting excludes map metadata, temporary block buffers,
normalization stacks, and operating-system file cache.

Default blocks have 512 records, configurable from 1 to 4,096. Smaller blocks
increase index overhead; larger blocks increase cold lookup work and the
minimum usable cache. Export and verification inherit bounded work defaults:
one million total records, 10,000 graph operations, 500,000 actions, and two
cooperative seconds. Setup/local reporting probes are outside those work counts.
Opening and status do not launch a solve; export only processes selected
existing data under its work budgets.

## Bounded 3×3 evidence

```sh
./target/release/shark tablebase pack-store .build/graph-store3.r818db \
  --output .build/graph-store3.r818gp --cache-mb 1 --block-entries 512 \
  --max-states 100000 --max-work 60000 --max-transitions 1000000 \
  --time-ms 10000 --json
./target/release/shark tablebase verify-pack .build/graph-store3.r818gp \
  --cache-mb 1 --max-work 60000 --max-transitions 1000000 --time-ms 10000 --json
cargo run --release -p shark-store --example audit -- \
  .build/graph-store3.r818gp .build/prefix3-complete.r818gt \
  --pack --samples 10000 --time-ms 10000
```

The rooted 3×3 pack contains **53,559 values in 105 blocks and 365,981 bytes**.
The same mutable database occupies 9,285,632 bytes: the pack is 25.37 times
smaller. It is 41.24% smaller than the 622,864-byte rooted portable table. These
comparisons use the same rooted state set; the separately repaired all-mask
table has 53,604 records.

Local bounded release measurements on 2026-10-24:

| Operation | Work seconds | Process peak RSS |
| --- | ---: | ---: |
| Revalidate/export 53,559 records and 710,902 actions | 2.064 | 7,356,416 bytes |
| Reopen/verify the full pack, 1 MiB cache | 1.911 | 3,407,872 bytes |

Verification retained 553,619 bytes of cache payload at reporting time. RSS
includes the rest of the process; operating-system file cache is additional.
Export and verification RSS were measured in separate child processes.

The sampled comparison covered 9,999 of 10,000 queries, with one missing query
and no value or optimal-action mismatches. After reference/source setup, pack
queries took 0.375 seconds versus 0.363 for the mutable store on the same seeds.
The earlier cache layout expanded small keys to full-width entries and took
4.733 seconds including setup for this audit; the compact-cache layout took
1.779 seconds including 1.404 seconds of setup. These small warm-file timings
are local observations, not general speed or large-storage claims.

The local measurement record retains bounded
export/verification timings, process RSS, sampled comparisons, and file digests.
The pack proves the 3×3 opening at −3 and recovers a legal optimal physical move
in one node. The 10,000-query differential audit distinguishes missing coverage
from value/action mismatches. Rooted completion does not establish all-mask
coverage; see the [coverage audit](capture-normalization.md).

Tests additionally cover every 2×2 mask against independent full-score minimax,
both normalization policies, block boundaries, small-cache eviction, restored
captures on larger boards, concurrent processes, deterministic export, atomic
replacement, malformed data, and resource-limited publication.

## Full-solve limits

Compaction shrinks published values; it does not remove the mutable solving
index or its working storage. The small 3×3 file fits in operating-system cache
and cannot establish multi-terabyte device throughput or a 5×5 state count.

For `N` records and default block size 512, the format's byte bounds are:

```text
minimum: 256 + 4*N  + 81*ceil(N/512)
maximum: 256 + 51*N + 81*ceil(N/512)
```

At the historical Shark count, these conditional bounds are about 342 TB to
4.20 PB, before solving-index storage, staging, and retained generations. The
native full 5×5 count and key distribution remain unknown. Applying the measured
3×3 bytes-per-state ratio would not produce a defensible full-board estimate.
The [physical sharded publisher](sharded-packs.md) now sorts one edge/hash range
at a time and retains a globally closed catalog, reducing transient space to a
function of the largest part. Mutable sharding, parallel computation, scalable
coverage, and stronger general playing evidence remain required. No full 5×5
enumeration or solve was run.
