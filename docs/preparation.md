# Resumable input preparation

Already consumed sealed volumes may now be [retired](job-retirement.md) while
later preparation continues. The journal, listing, source receipts and rank
cursors remain; resuming preparation does not require earlier sealed payloads.
Enable this through the coordinator's opt-in `--retire-jobs` flag.

Completed journals now become [1,040-byte checkpoints](completed-preparation.md)
automatically. They retain the same source/layout/epoch/cursor metadata and
support replay after consumed payloads have been retired. Partial journals still
use the transactional format described below. The measurements later in this
document record the older, larger completed journal files.

The packed coordinator now uses `prepare-position-stream`. It checkpoints
validated physical ranks, task CRCs and index bytes, and exposes completed
volumes before the whole layer is ready. Workers can consume that sealed prefix
while later input is still being prepared. A quota stop does not split a task
or change the configured volume layout.

`prepare-position-bundles` remains the atomic exporter and reference path.
Existing atomic packages and individual task files are still accepted by the
coordinator. The sealed volume format stays `R818WB01`; worker results, source
receipts and solve-epoch fences are unchanged.

## Native and coordinator use

```sh
./target/release/shark tablebase build-position-store .build/stream2.r818db \
  --size 2 --census-only --cache-mb 1
./target/release/shark tablebase prepare-position-stream .build/stream2.r818db \
  --output .build/stream-layer0 --bundle-mb 1 --shard-bits 0 \
  --max-work 1000 --batch-states 64 --seal-copy-mb 1 --cache-mb 1 --json
```

Rerun the same preparation command to resume. A quota stop returns a nonzero
exit with `checkpoint_retained:true`, the retained/published counts and a stop
reason. Work, time, state, task and artifact allowances may be raised. Routing
bits, task-state cap, volume size and index-scratch layout must remain the same.
`--bundle-bytes` and `--seal-copy-bytes` allow exact byte caps when needed.

The coordinator uses this path by default for `--job-layout packed`:

```sh
python3 tools/graph_workers.py --work-dir .build/stream-workers2 --size 2 \
  --workers 2 --cache-mb 1 --open-parts 1 --max-seconds 30 \
  --prepare-work 1000 --worker-work 1000 --ingest-work 1000 \
  --bundle-mb 1 --index-scratch-mb 1 --seal-copy-mb 1 \
  --step-time-ms 5000 --scratch-mb 1 --sort-mb 1
```

Preparation work defaults to `--max-work` unless `--prepare-work` is supplied.
Its index-copy allowance is separate from graph work. The runner continues
work/time/I/O quota stops that make progress, consumes available sealed volumes
in order, and prepares more input afterward. State/task/artifact cap stops or
zero-progress steps stop with the checkpoint retained. The overall invocation
deadline still bounds all commands.

Each layer directory is now an owned preparation workspace until complete.
It contains `preparation.r818db`, a manifest, a volume listing, and sealed input
files. Only the sealed volume files are immutable during preparation. The
manifest's `volumes` count defines the published prefix of `volumes.txt`;
consumers must read exactly that prefix. A crash can leave an uncommitted
listing tail or a renamed file that is not published yet. Listing every
`.r818jobs` file is therefore not a publication test.

## Stable source and durable checkpoints

After census, source identities are fixed. Scores and the source solve cursor
may change, but score updates do not change edge/hash/rank order. Preparation
records the complete source identity, solve epoch, census count, original solve
cursor/count, layer, generation and fixed layout. It resumes strictly after its
last validated representative, without scanning the earlier rank payload.

The source may advance only through the prefix already published by this
preparation. This permits ordered ingestion of sealed volumes. Advancing beyond
that prefix, changing the census/configuration or starting another solve epoch
is rejected. Completed preparation can be replayed after later layers advance,
provided the source identity and epoch still match. It does not rewrite its
sealed volumes.

The journal uses a 384-byte `R818BP01` context and 640-byte `R818BC01` checkpoint
in a redb metadata table. Checksums bind the checkpoint to its context. It saves
prepared and published row/task counts, physical cursors, sealed byte totals,
the current volume/task state, rolling CRCs, committed file lengths and index
copy position. Counts, cursor padding, frame bounds and scope are checked
before files are recovered. The journal's exclusive database lock permits one
producer per preparation directory.

Before checkpoint commit, rank and index buffers are flushed and synced. The
metadata transaction has immediate durability. An abrupt exit can leave extra
file bytes, an index append or a patched task header beyond the last checkpoint.
Resume truncates only these owned uncommitted tails and reconstructs the current
mutable task header from metadata. Committed rank payloads are retained. Missing
committed bytes are an error; they are not filled with invented data.

Index sealing also resumes. A bounded stream appends the temporary index to the
volume and commits its copy position. Only after the full index and final header
are synced does the producer rename the volume, sync the directory, append and
sync its listing entry, then advance the journal and manifest. If a crash occurs
after rename but before publication commit, resume recognizes the exact bound
header and adopts that volume rather than replacing it. The old manifest never
exposes an unfinished volume.

Directory creation itself uses an owned, synced staging directory and atomic
rename. An existing unrelated directory is not adopted. Prepared directories
are tied to one source epoch; [score recovery](worker-recovery.md) creates a new
epoch namespace and leaves the earlier preparation available for diagnosis.
As with the other immutable formats, CRCs protect integrity and context rather
than authenticate an attacker. Callers must preserve committed inputs.

## Resource and planning implications

Graph work counts newly attempted representatives. A batch holds at most
4,096 complete row operations. The current rank and canonicalization state,
stream buffers and index-copy buffer remain bounded; there is no all-task or
all-layer list in memory. Index copies use a 64 KiB buffer and respect
`--seal-copy-mb` independently of graph work. File sync and operating-system
recovery can extend latency around cooperative time limits.

The immutable volume, rank, task-index and result bounds in
[packed tasks](packed-jobs.md) still apply. Preparation reserves 2,048 bytes for
the manifest and 26 bytes per volume-listing entry. Its artifact bound includes
sealed files and the current volume's final logical bytes; temporary index
staging has its own cap. The journal and its pages/spare capacity are additional.
Source and preparation-journal caches each use `--cache-mb`.

The journal has 1,026 context/checkpoint key/value bytes per layer before table
metadata, database pages and spare capacity. Only one rank/index staging pair
is active. Preparation checkpoints therefore do not add a row-sized second
mutable index. A crash can leave extra uncommitted staging bytes until resume.
Published volume bytes are retained and are not recopied or relabeled on restart.

This removes the requirement that a huge layer finish in one preparation
invocation and allows consumers to start from its sealed prefix. It does not
parallelize the mutable census, preparation or source verifier. Mutable
sharding, remote dispatch, safe data retirement, native full-board counting,
stronger reductions and stronger general play remain unfinished. Cold-data
rates and journal growth still need representative measurements before a full
solve plan is credible.

## Verification

Tests exercise one-row preparation stops, multi-step index copies, reopen and
no-op replay, both source epochs, fixed-layout enforcement and source-cursor
fences. Sealed files remain byte-identical while consumers advance the source
and later preparation continues. The resulting 2×2 values and returned actions
are checked against independent minimax, including forced hash collisions.

A real child process leaves uncommitted rank/index writes and a patched task
header, then exits without destructors. Resume keeps the earlier checkpoint and
completes correct input. Another test reconstructs the rename-before-publication
crash window, and malformed checkpoint counters with repaired checksums are
rejected before file truncation. The coordinator is tested through one-row
preparation, worker/ingestion quotas, replay and epoch recovery.

Bounded 3×3 early-consumption measurements, injected file-tail recovery and the
final reference-pack comparison are retained in
local the measurement record. No full 5×5
solve or enumeration is required for this calibration.

The layer-13 calibration prepares 6,157 rooted 3×3 rows in seven calls capped
at 1,000 rows. Three 8,000-byte-cap volumes contain 2,485, 2,485 and 1,187 rows;
the first two are computed and ingested before preparation finishes. Preparation
command times sum to 1.902 seconds. After the second checkpoint, an injected
task-header overwrite plus uncommitted rank/index tails are repaired while
retaining the earlier rank prefix. Later preparation leaves both published
volumes byte-identical. Replay prepares zero rows and commits nothing.

The journal retains 4,399,104 file-capacity bytes / 1,691,648 allocated bytes for
1,026 context/checkpoint key/value bytes. The input volumes total 20,103 bytes.
Bounded native continuation and independent verification recover margin −3;
the resulting 365,981-byte pack matches the earlier reference exactly.

A fresh complete coordinator workflow also verifies all 53,559 rooted 3×3 rows
and exports another byte-identical pack. It uses 69 preparation commands and
24 journals, retaining 108,138,496 file-capacity bytes / 40,353,792 allocated
journal bytes. Its 69.713-second wall observation includes concurrent validation
load and is not an isolated performance or scaling benchmark. Each small layer
fits one volume, so only one solver worker is active despite a maximum of two.
The command-duration and whole-workflow observations are retained in the record.

Debug and release workspace suites pass 147 tests. The preparation tests pass
again in both profiles after the bounded manifest-read follow-up; Clippy,
formatting and Python syntax checks pass. No full 5×5 solve or enumeration ran.
