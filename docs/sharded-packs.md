# Immutable graph shards

A shard catalog publishes solved graphs from the [compact mutable index](position-store.md)
as separate immutable files. Export sorts one edge/hash partition at a time,
so transient space depends on the largest selected partition rather than the
whole table. The catalog supplies dependency closure across files; an individual
part cannot be opened as a standalone [graph pack](graph-packs.md).

This implements physical publication and shared exact search inputs. The mutable
solver still has one database and one writer. [Layer jobs](graph-workers.md)
now compute through independent processes and ingest with transactional receipts.
The [incremental publisher](incremental-shards.md) now appends verified layers
while preserving old parts. Distributed dispatch, mutable index sharding and
full-board coverage enumeration remain unfinished.

## Commands

These commands build and prove the small 2×2 game:

```sh
./target/release/shark tablebase build-position-store .build/shards2.r818db \
  --size 2 --cache-mb 1
./target/release/shark tablebase shard-position-store .build/shards2.r818db \
  --output .build/shards2.r818gs --shard-bits 2 --cache-mb 1 \
  --sort-mb 1 --scratch-mb 1 --max-artifact-mb 16
./target/release/shark tablebase verify-shards .build/shards2.r818gs \
  --cache-mb 1 --open-parts 1 --json
./target/release/shark tablebase status-shards .build/shards2.r818gs --json
./target/release/shark tablebase probe-shards .build/shards2.r818gs --json
./target/release/shark analyze --size 2 --graph-shards .build/shards2.r818gs \
  --tb-cache-mb 1 --shard-open-parts 1 --tt-mb 0 --depth 0 --nodes 1 --json
```

The analysis returns exact future margin +2. `play --graph-shards CATALOG` retains
the same reader for hints. Select one graph source from `--graph-shards`,
`--graph-pack`, `--position-store`, `--graph-store`, and `--reduced-table`.
Raw colex leaves can still accompany a graph source. Missing coverage falls
back to search; corrupted data produces an error.

`--max-remaining E` selects a closed solved edge prefix after census finishes.
Every selected row must already have an exact score. A full export additionally
requires completed source verification. A prefix that omits the opening reports
its root value as unknown; it does not certify the full game.

## Partitioning and bounded resources

The source multimap orders records by remaining edges and a stable CRC64 of the
full canonical graph. Export uses the high `B` bits of that stored hash to form
each part. `--shard-bits` accepts 0–16, defaults to four, and cannot exceed the
source hash width. Zero- and one-bit diagnostic source hashes are supported.
Hashes route records; complete reconstructed graph keys determine identity.
Collisions never merge unequal graphs or substitute their values.

Each part is externally sorted into exact graph order using the existing
bounded [sorter](graph-packs.md#external-sorting-from-the-compact-mutable-index).
The next part starts only after the prior part is complete and transient
accounting returns to zero. Limits are checked before extending logical data:

| Limit | Default | Accounts for |
| --- | ---: | --- |
| `--max-part-states` | 1,000,000 | Largest individual partition |
| `--sort-mb` | 4 MiB | Raw sort record buffer |
| `--scratch-mb` | 256 MiB | Live sort runs, current output and staged index |
| `--merge-fan-in` | 16 | Simultaneously open sort inputs, range 2–64 |
| `--max-artifact-mb` | 1,024 MiB | New catalog and completed part data |
| `--cache-mb` | 16 MiB | Source cache or shared reader payload cache |
| `--open-parts` | 8 | Open reader part files, range 1–64 |

State, graph-operation, attempted-cut, cancellation, and cooperative time caps
also apply. `--no-time-limit` only removes the time cap. The scratch quota
excludes the source database, retained generations, and filesystem metadata;
completed output has the separate artifact quota. Neither quota measures
physical disk allocation or system file cache. The time cap is cooperative
and does not interrupt a kernel read or sync operation.

For a selected largest partition `L`, block size 512 and merge fan-in 16, the
existing conservative logical staging bound becomes:

```text
max(100*L + 32*(64*15+2),
    101*L + 288 + 81*ceil(L/512),
    256 + 51*L + 162*ceil(L/512))
```

At the default cap of one million records this is 101,158,562 bytes, about
96.5 MiB. This is an upper bound for transient data with those settings, not a
prediction of output size. No uniform hash distribution is assumed: an oversized
partition fails instead of overrunning the cap. Increase partition bits or an
explicit cap and its associated budgets when needed.

Reader payload memory and open handles have independent limits. Closing a
part retains its verified cached blocks and index entries. At most 256 reader
layouts are retained; LRU eviction reserves the target part's complete local
allowance before any cache growth. Catalog pages plus all part payload caches
stay within `--cache-mb`. Layouts, hash-map bookkeeping, graph labeling, and
temporary decode buffers contribute additional bounded process memory. Each
process owns its own reader/cache; a shared handle serializes access with a
mutex. Closing a file therefore does not force repeated block decoding on
cross-part cache hits.

## Publication and verification

Export holds one consistent read snapshot. It reconstructs each physical row,
checks its canonical normal form and full identity, rejects duplicate equivalent
rows, and recomputes its Bellman recurrence against the source snapshot. The
part writer checks exact key order and membership, adds context-bound index and
payload checksums, and reads back its completed index. A final catalog open
checks the anchor and source root when covered.

Files live in a newly owned sibling generation directory. The exporter syncs
the completed data and catalog, then atomically replaces the destination
catalog. A prepublication failure removes only that new generation and retains
the previous catalog. A failure after rename can report a sync error after the
new catalog is already visible. Process termination can leave an unpublished
generation for later cleanup. Export has no resume checkpoint; source solving
remains resumable.

Generation directories are retained because current catalogs and existing
readers can reference their parts. Version-two catalogs share generations.
There is no garbage collector or reader lease protocol yet. Delete a generation
only when no current catalog or live reader references it. Move or copy a
catalog together with every referenced sibling generation directory;
moving the catalog alone loses its data.

`verify-shards` clears cached data, checks the catalog again, scans every
descriptor and every record, verifies checksums and partition membership, and
recomputes every dependency/value across files. It checks counts, contiguous
block offsets, key order, bounds, root coverage, and total logical artifact
bytes. Parts are not independently closed: removing a required child part is
an error. A normal open checks metadata and the root/anchor dependencies;
full Bellman verification remains a separate explicit command. CRCs detect
accidental corruption and context mismatch; they are not signatures.

Tests compare every physical 2×2 query and returned action against independent
minimax. They also cover tiny 5×5 capture prefixes, partial solved exports,
forced hash collisions, corrupt data with repaired checksums, replayed parts
from another generation, failed quotas/cancellation, old-reader retention,
single-handle cache reuse, and concurrent read-only processes while the source
database is locked.

## Bounded 3×3 measurement, 2026-10-24

The existing verified rooted 3×3 source published 53,559 values and 710,902
checked cuts into 293 parts at four prefix bits. The catalog and data total
583,439 logical bytes, including a 25,856-byte catalog. The largest part has
659 records and 5,904 bytes. Export took 5.765 seconds with 8.29 MB peak process
RSS, a 1 MiB source cache and sort buffer, and a 1 MiB scratch cap.

Peak transient staging was 37,642 bytes, versus 5,355,996 bytes for the same
source's global sort: about 142 times less. Published data grew from 365,981
to 583,439 bytes because of per-part headers, block rounding and prefix resets.
The source database remains 8,433,664 bytes and is retained.

Reopened full verification took 2.294 seconds with a 1 MiB payload cache, one
open part file and 5.47 MB process RSS. Its final payload cache was 932,162
bytes across 256 cached layouts. The first reader implementation discarded
decoded data on handle eviction and hit a 60-second cap; the independent cache
and handle limits fix that regression without increasing the handle limit.

A deterministic 10,000-query comparison against the repaired portable reference
had zero value/action mismatches: 9,999 queries were covered and one was missing,
matching the rooted source's known coverage gap. Native analysis proved the
opening margin −3 in one node. The local measurement record
retains commands, checksums, resource observations and failed baseline runs.
These files fit in system cache; this does not measure large-device throughput,
full-board complexity, or worker scaling.

## Disk format

All integers are little endian except the graph words and source hash described
below. Catalog paths are relative to the catalog's directory.

The `R818GC01` version-one catalog starts with a 256-byte checksummed header.
The [version-two extension](incremental-shards.md#version-two-encoding) adds
explicit per-part generation references without changing descriptor sizes.
It contains the 120-byte graph configuration, a 16-byte generation identifier,
state/part/artifact counts, edge bound, partition/hash widths, graph bounds,
root coverage, a full canonical anchor, slot count, and block-entry setting.
For edge bound `E` it has exactly `(E+1)*2^B` fixed 64-byte descriptors. Empty
slots are zero-filled. Nonempty descriptors contain state/block/byte counts,
the part header CRC, graph bounds, and a CRC bound to catalog identity and slot.
The reader pages descriptors from disk rather than allocating a full index.

The source fingerprint is CRC64-ECMA over the canonical key's six big-endian
64-bit words, unchanged from the mutable index. With source hash width `H`,
the prefix is `(hash >> (H-B)) & (2^B-1)`, or zero for `B=0`. Slots are
`(edges << B) | prefix`.

Data resides at
`.r818-shards-<32 generation hex digits>/<edge in two hex digits>/<prefix in four hex digits>.r818part`.
Each part uses `R818GP03`, version three, with the existing pack's 256-byte
header, prefix-coded payload and 81-byte block index. Its header declares a
part scope, source hash width, exact edge layer, partition bits/prefix, and
generation. These fields bind index/payload checksums to the matching catalog.
Its anchor is its greatest full record key. Shared source-root normalization
is checked once in the catalog; each row is checked during full verification.

Closed single packs remain `R818GP02` and byte compatible. Raw parts are
rejected by `Pack::open`; a catalog is required to validate their shared scope.

For `N` values, `P` nonempty parts and `Q` total blocks, logical artifact bytes
are between `catalog_bytes + 256*P + 4*N + 81*Q` and
`catalog_bytes + 256*P + 51*N + 81*Q`. Block rounding is per part, so
`ceil(N/512) <= Q <= ceil(N/512)+P-1` at block size 512. Physical allocation,
directory metadata, source data, scratch, and retained generations are extra.

At most 3,997,696 slots exist for a physical 5×5 root at 16 prefix bits, making
the catalog 255,852,800 logical bytes. At the historical Shark count this is
an average of about 20.6 million records per slot; the default one-million
per-part cap cannot publish that conditional scenario. Actual maxima and the
native full-board count are unknown. The [estimate](solve-estimate.md) keeps
those assumptions explicit. No full 5×5 solve or enumeration was launched.
