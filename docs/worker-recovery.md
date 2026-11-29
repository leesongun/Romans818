# Recovering failed worker scores

An accepted worker result can have a legal score and correct checksums while
still being wrong. Ingestion deliberately avoids repeating the worker's entire
calculation. The independent ascending verifier detects a false Bellman value
before the source can supply exact search results.

The compact position store can now recover without repeating its census.
`restart-position-solving` commits a new **solve epoch** and invalidates the
unverified score suffix through metadata. Existing graph identities, physical
representatives and score bytes stay on disk. Scores above the new cursor are
stale until overwritten. This is a constant-size metadata transaction, rather
than a scan that clears a potentially enormous index.

## Recover a verifier failure

Stop the coordinator before changing its source. If verification failed, retain
its committed successful prefix and recompute everything after it:

```sh
./target/release/shark tablebase restart-position-solving \
  .build/workers2/source.r818db --from-verified --cache-mb 1 --json
python3 tools/graph_workers.py --work-dir .build/workers2 \
  --workers 2 --cache-mb 1 --max-seconds 30 --step-time-ms 5000
```

The source must be in the verification phase for `--from-verified`. That prefix
contains only complete transactions that the verifier successfully checked.
A failure rolls back its current transaction, so recomputation may include
additional rows from the failed batch. The failed row itself is always in the
suffix. Subsequent parents can depend on it; retaining only this earlier prefix
avoids assuming which later worker results were affected.

Omit `--from-verified` to recompute **all** scores after a completed census:

```sh
./target/release/shark tablebase restart-position-solving \
  .build/workers2/source.r818db --cache-mb 1 --json
```

Both modes retain the census, increment the epoch, reject jobs from earlier
epochs, and require verification before the source becomes exact again.
The native `build-position-store` command can also resume the recomputation;
workers are optional. A census in progress cannot be restarted this way.
This repairs computed scores, not damaged graph identities or filesystem data.

For `N` rows and a retained prefix of `P`, a successful native recovery performs
`N-P` score evaluations and `N-P` verifier operations. It performs no census
expansions. The transition counter retains historical committed work; it does
not reset when the epoch changes. During solving, `solved` starts at `P` and
`verified` is zero. Entering verification restores its count/cursor to `P`.
`reused_verified_prefix` reports that retained prefix explicitly.

## Reuse immutable inputs

Recovery can start late in the database. Publishing a fresh copy of its entire
lower prefix would undermine the benefit of retaining it. An earlier published,
closed catalog can instead supply dependencies:

```sh
python3 tools/graph_workers.py --work-dir .build/workers2 \
  --reuse-snapshot .build/workers2/lower.r818gs \
  --workers 2 --cache-mb 1 --max-seconds 30 --step-time-ms 5000
```

The runner reuses this catalog for covered layers and publishes fresh lower
inputs for later uncovered layers. It never updates the supplied snapshot.
If that snapshot occupies this epoch's usual `lower.r818gs` path, new publication
uses `continued-lower.r818gs` instead.
Every worker still requires an exact graph-configuration match. A direct worker
command uses `--graph-shards CATALOG --reuse-snapshot` for the same behavior.

Normally a worker requires its input catalog's maximum edge count to be below
its job's layer. With snapshot reuse enabled, the catalog may also contain the
parent and higher layers. Evaluation nevertheless requests **only strictly
lower child graphs**, with an explicit descending-layer check. It computes every
parent anew and does not consult its old score. Missing children, mismatched
configuration and corrupt accessed data remain errors. The input has the same
trust contract as other immutable catalogs: use a successfully published closed
snapshot, and use `verify-shards` for a separate full audit when required.

Snapshot reuse does not copy or repair a catalog. Keep its catalog and every
referenced generation available for all workers. Previously published snapshots
remain valid when their source begins a new solve epoch because their graph
values and configuration are immutable. Source publication is separately gated
by the fresh cursor; stale mutable scores cannot enter a new pack or catalog,
including through an incremental-publication no-op.

## Durable fences and compatibility

New databases start at epoch zero, retaining the existing `R818PX01`, `R818WJ01`
and `R818WR01` encodings. The first explicit restart atomically upgrades the
152-byte source identity to `R818PX02` and stores a 96-byte `R818SE01` metadata
record. It contains the nonzero 64-bit epoch, active flag and retained verifier
count/cursor. Older binaries reject the new identity instead of ignoring the
freshness fence. The graph-row layout and immutable pack/shard formats do not
change. There is no downgrade operation.

Recovery jobs and results use `R818WJ02` / `R818WR02`, with version two and their
epoch in header bytes 248–255. Header and payload checksums bind that epoch;
the manifest reports it too. The epoch-zero checksum seed and reserved bytes
remain unchanged. Nonzero epochs add the `R818JOB2` domain and epoch to the
payload seed. Ingestion checks the current epoch before accepting even a
completed receipt, and again in each write transaction.

Epoch-zero receipts keep their original 28-byte key. Later receipts prepend the
eight-byte epoch, making a 36-byte key; the 544-byte value still binds both full
headers and the committed position/CRCs. Previous receipts remain for diagnosis
but cannot make an earlier attempt's job current. Epochs fence attempts in one
source database; this is not a distributed source-identity or lease protocol.

The local runner keeps epoch-zero packages in the original work directory.
Recovery jobs, results, progress and newly published catalogs go under
`epoch-<16 hex digits>/`. It reads the source epoch on each iteration, so it
cannot mistake old completion markers for new work. It retains earlier files
and generations. Recovery is an explicit operator action; automatic fault
attribution, remote leases and safe data retirement remain future work.

To audit every row again after completion, run `verify-position-store`. Starting
that full audit clears the retained prefix while preserving the epoch. As
before, an interrupted verification command resumes its committed cursor.

## Validation

Tests inject a legal-parity false score with repaired worker checksums, show
that verification refuses completion, then repair the suffix and compare every
physical 2×2 value and returned move with independent minimax. Additional tests
cover failed batches, partial version-two receipts across reopen/resume, old
completed receipts, multiple epochs,
stale-score publication, corrupt epoch metadata, a tiny forced 5×5 tail, and
real coordinator subprocesses through both restart modes. Reusing a higher
snapshot produces exactly the same result bytes as using strict lower inputs.
A separate bounded 2×2 run checks fallback publication when the supplied
snapshot occupies `lower.r818gs`: new layers go to `continued-lower.r818gs`,
the input snapshot stays byte-identical, and the source completes correctly.

Bounded 3×3 recovery measurements and their limits are recorded in
local the measurement record.
The calibration copies the already verified 53,559-row source and stops a fresh
audit at 53,504 committed rows. It does not inject a false score; the separate
tests above exercise actual wrong worker results. Preparing that checkpoint
took 6.669 seconds and is separate from the following recovery times:

| Recovery stage | Observed wall time / result |
| --- | --- |
| Commit worker recovery epoch | 0.027 seconds, including process startup/open/status |
| Recompute and verify 55 rows through two workers | 1.120 seconds; 23 jobs; no new catalog or part files |
| Recompute and verify the same suffix natively | 0.033 seconds; exactly 110 graph operations and 2,010 cuts |
| Independently validate and export the whole recovered source | 3.604 seconds; all 53,559 rows |

Both paths preserve the census and recover opening margin −3. The exported
365,981-byte pack matches the earlier verified reference byte for byte. The
reused catalog and all 293 part files also match their earlier digests. The
worker source retains 6,238,208 file bytes after recovery versus 4,337,664 before;
receipts and database spare capacity are retained, so this is not a per-row
storage measurement. The native copy retains 4,337,664 bytes.

These observations use small cached data. They do not establish full-board
throughput, a scalable scheduler or a months-long solve estimate. The debug
and release workspace suites each pass 137 tests; Clippy, formatting and Python
syntax checks pass. No full 5×5 solve or enumeration was launched.
