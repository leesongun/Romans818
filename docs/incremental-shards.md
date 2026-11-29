# Incremental shard publication

`extend-position-shards` adds solved edge layers to an existing immutable
catalog without decoding, sorting, copying or rewriting its old part files.
The [worker coordinator](graph-workers.md) now uses this path for its lower
inputs. Full replacement through `shard-position-store` remains available.

```sh
./target/release/shark tablebase build-position-store .build/update2.r818db --size 2
./target/release/shark tablebase extend-position-shards .build/update2.r818db \
  --output .build/update2.r818gs --max-remaining 0 --json
./target/release/shark tablebase extend-position-shards .build/update2.r818db \
  --output .build/update2.r818gs --max-remaining 4 --json
./target/release/shark tablebase extend-position-shards .build/update2.r818db \
  --output .build/update2.r818gs --json
./target/release/shark tablebase verify-shards .build/update2.r818gs --json
```

The first call creates an ordinary `R818GC01` catalog when the destination does
not exist. Extending it upgrades to `R818GC02`, version two, whose descriptors
can reference parts from several immutable generations. Repeating a covered
bound validates catalog metadata and returns a no-op: neither catalog bytes nor
data files change. Decreasing the edge bound or changing the source identity,
hash width, partition bits or block size is rejected. Rebuild explicitly when
changing the layout. A full extension requires completed source verification;
an explicit edge prefix can be published after census when its scores exist.

## Verification and consistency

The operation takes one source snapshot and serializes shard publishers on the
same `PositionStore` handle. The CLI source database is exclusive, and the local
runner also holds its workspace's coordinator lock. Use one publisher per
catalog. The final base-header check detects a replacement observed before
publication; this is not a distributed compare-and-swap or lease protocol.

The base must match the graph configuration, source hash width, partition
layout and block size. Its header, root/anchor probes, every descriptor checksum,
and descriptor totals/bounds are checked. Old parts are reused as previously
verified immutable inputs. Their payloads and recurrences are **not** scanned
again during an update; `verify-shards` remains the explicit full audit.

For new layers, export reconstructs exact physical representatives and checks
normal forms, full identities, duplicate identities and solved score encodings.
It externally sorts one new partition at a time and writes parts to a newly
owned generation. A separate streamed pass recomputes every new row's Bellman
maximum against the final union of old and new parts. Thus validation uses the
published child values, rather than trusting that older mutable source values
still match the base. Every child has fewer edges, so a verified closed base
plus verified new layers establishes a closed extension.

The new catalog is synced and atomically renamed after those checks. Failure
before publication removes only newly owned files and retains the old catalog
and its referenced parts. Old readers retain their catalog inode and continue
opening the same immutable part paths. A post-rename directory-sync error can
report failure after the new catalog is visible; a retry at the same bound is
a no-op. Process termination can leave an unpublished generation or temporary
directory, as with full publication.

Generation directories are now shared by current and older snapshots. **Do not
delete a generation while any current catalog or live reader references it.**
Moving a v2 catalog requires every referenced sibling generation, not just the
catalog's own generation directory. There is no automatic collector or reader
lease protocol yet. The API's `generation_directory()` returns only the
catalog's own generation; it is not a list of all required data directories.

## Budgets and reports

For an extension, `--max-states` and per-part limits cover newly selected rows.
The work cap covers identity validation and union verification, normally two
graph operations per new record. Attempted-cut counts cover new-row recurrence
verification. Setup and bounded root/anchor probes remain separate from these
pipeline counters. Metadata copying and graph operations obey the cooperative
time/cancellation cap.

`--max-artifact-mb` covers the new catalog and newly written parts. Reused parts,
the source, prior catalog inodes held by readers, filesystem overhead and
unpublished leftovers are additional. The scratch bound remains a function of
the largest **new** partition, as described in [sharded packs](sharded-packs.md).
An unchanged-bound no-op writes no bytes and needs no graph work, but still
reads/validates catalog metadata and performs opening probes.

JSON separates `new_states`, `reused_states`, `new_parts`, `reused_parts`,
`new_file_bytes` and `reused_file_bytes`. Total `states`, `parts`, `blocks` and
`file_bytes` describe the published union. `new_file_bytes + reused_file_bytes`
equals `file_bytes`; on a no-op the existing catalog is reused too. Largest-part
statistics describe the whole catalog. Metadata-only extensions across an empty
edge layer write a catalog but no graph rows or part files.

The catalog table is streamed with bounded buffers. Consecutive descriptors are
buffered and zero ranges remain sparse. Memory does not grow with the number of
parts. Reader payload caching and file handles retain their separate limits;
the existing 256-layout cap also applies across shared generations.

## Version-two encoding

`R818GC02` uses the same 256-byte catalog header and 64-byte descriptor layout
as version one. The header version is two; the descriptor checksum context adds
the `R818GC02` domain after the previous catalog identity. Bytes 40–55 of each
descriptor contain its part's 16-byte generation identifier. Bytes 34–39 remain
zero. Version-one descriptors keep bytes 34–55 zero and implicitly select the
catalog's generation. A v2 reader supports both forms; a v1 reader rejects the
new version instead of interpreting a different path.

Every reused descriptor is decoded and checksummed under the old catalog, then
re-encoded under the new catalog's identity while preserving its part generation.
`R818GP03` part bytes are unchanged. Their own header scope, index and payload
checksums remain bound to that part generation, layer and hash prefix. Copying
or replaying an unrelated file without its matching descriptor context fails.
Checksums protect integrity and context, not authenticity against an attacker.

Only descriptor tables are rewritten for old layers. A physical 5×5 bound at
16 hash bits still has at most 3,997,696 slots and 255,852,800 catalog bytes;
streamed metadata work remains much smaller than rewriting the full graph data.
This does not solve mutable-index capacity, task-file count, garbage collection,
distributed scheduling or the unknown native full-board state count.

## Bounded evidence, 2026-10-24

The same rooted 3×3 worker pipeline completed 53,559 rows in 35.466 seconds with
two workers, independent 1 MiB caches and one open part per worker. The earlier
whole-prefix workflow took 84.530 seconds across a capped invocation and its
resume. Those are small local observations with different interruption overhead,
not a controlled worker-scaling estimate. The earlier serial whole cycle without
publication still took 14.795 seconds.

All 23 lower-input publications together used 6.355 seconds of command duration.
The runner now records command-duration sums and counts; overlapping worker
durations are not additive wall time. Before final root publication, data occupied
292 distinct part files and 557,234 logical bytes. The earlier retained/unpublished
whole-prefix generations held 3,194 files / 5,370,375 bytes, including interrupted
work. Every current part in the new run was written once.

Final publication added only the root row: 53,558 rows and 292 parts were reused,
one part was added, and 26,205 new logical bytes were written in 0.0199 seconds
of export work. It passed with a one-record state cap, two-operation work cap,
1 MiB artifact quota and 1 MiB scratch quota. The complete union has 293 parts
and 583,439 logical bytes. Full reopened verification checked all 710,902 cuts
in 2.230 seconds with one open part and a 1 MiB payload cache.

A separately exported 365,981-byte pack is byte-identical to the earlier verified
reference. Tests compare every physical 2×2 value and move against independent
minimax across v1/v2 transitions and forced hash collisions. They cover unchanged
old part bytes/readers, resource failures, no-op and empty-layer updates,
descriptor corruption/downgrades, and a false new-layer score with valid database
checksums. The false score fails union verification before replacing the base.
Commands, checksums and raw observations are in the
local measurement record.
No full 5×5 solve or enumeration was run.
