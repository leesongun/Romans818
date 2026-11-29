# Completed preparation checkpoints

Streaming preparation now replaces a completed layer's redb journal with a
1,040-byte immutable checkpoint. This happens automatically in
`prepare-position-stream` and `prepare-mutable-stream`, including when replaying
a completed journal from an older version. Partial preparation continues to use
the existing transactional journal and recovery rules.

The replacement retains every context and checkpoint field. It needs no worker
result or ingestion receipt: preparation is finished once all its inputs have
been durably published. Workers may still be using those inputs. Their payloads,
results, receipts and independent source verification follow the existing
[worker](native-workers.md) and [transport retirement](job-retirement.md) rules.

## Replay and publication

The preparer validates the source identity, census, solve epoch, fixed layout
and saved physical cursors before any replacement. All rows and task counts must
already be sealed, with no active volume. It repairs only the owned staging and
listing tails left by an interrupted publication; committed volume bytes are
unchanged. Previously retired input payloads are not needed for completed replay.

The new checkpoint is written in owned staging, synced, then atomically renamed
over `preparation.r818db` after closing redb. The containing directory is synced
afterward. An interruption before rename leaves the complete old journal;
after rename, the complete compact checkpoint supplies the same metadata.
Completed replay syncs the directory again, covering a prior interruption
between rename and its directory sync before acknowledging success.
Readers reject truncated, extended, corrupt or unfinished compact records.
Leaf symlinks and replaced journal files are rejected. Preparation directories
remain owned workspaces; callers must exclude external file rewriters.

Preparation holds its source operation gate, serializing producers using the
same source handle. Existing immutable-row and source epoch/cursor rules remain
in effect. A completed checkpoint cannot be reopened for appending prepared rows. A new solve epoch
requires its own preparation namespace. Replaying a compact checkpoint performs
zero graph work and commits no redb transaction.

The filename is retained for compatibility with package paths, but its completed
contents are now `R818PC01`, not a redb database. New readers accept both old
journals and compact checkpoints. Older preparers cannot read the new checkpoint;
immutable worker input/result formats and their readers are unchanged.

| Offset | Bytes | Contents |
| --- | ---: | --- |
| 0 | 8 | `R818PC01` |
| 8 | 4 | Little-endian version 1 |
| 12 | 4 | Little-endian total size 1,040 |
| 16 | 384 | Original `R818BP01` context, including its checksum |
| 400 | 640 | Original `R818BC01` checkpoint, including its context-bound checksum |

The two embedded records use their existing validation. The outer magic, version
and exact length are checked separately. Checksums protect integrity and binding;
they are not authentication or game proofs.

## Reporting and resource limits

Preparation JSON reports `journal_bytes` as the current checkpoint file length.
The new `reclaimed_journal_bytes` field counts logical file capacity replaced in
this call. A replay reports zero reclaimed bytes. Migration of a legacy completed
journal reports `progressed: true` even though no new rows, volumes or source
scores are produced. `commits` continues to count preparation database commits.
The coordinator totals this field as
`reclaimed_preparation_journal_bytes_this_run`.

Replacement stages 1,040 bytes and holds one extra file descriptor. It has no
row-sized allocation, all-volume scan or database compaction pass. Sync and close
latency remain cooperative with time limits. The coordinator creates one package
per edge layer in a solve epoch. With at most 61 layers on 5×5, its completed
checkpoint payloads total at most 63,440 bytes per epoch, before filesystem
allocation, manifests, listings, markers and
abandoned staging from process failure. Extra direct preparation packages and
retained epochs add metadata. An active journal and the native source
index, receipts, redo journal and immutable dependencies remain additional.

`reclaimed_journal_bytes` is not filesystem space guaranteed to become free.
Allocation units, snapshots and retained aliases can change actual disk usage.
Previously completed coordinator packages are not swept automatically: replay
their original preparation command with the same layout to migrate them.

## Verification and measurements

New tests reconstruct a legacy completed journal, migrate it, consume and retire
its inputs, and replay the compact checkpoint. They reject malformed records,
valid-checksum unfinished metadata, changed layout/source/epoch and leaf
symlinks; cancellation leaves the old journal available. Concurrent producers
serialize correctly. Child processes exit with partial or synced unpublished
replacement files and immediately after rename; subsequent replay retains the
same complete metadata. Existing streaming crash/recovery and independent
small-game value/action checks remain in the validation scope.

An in-place migration of the previously completed rooted 3×3 native workspace
replaces 24 journals totaling 107,692,032 logical bytes with 24,960 bytes.
Reported allocated bytes for those files fall to 98,304. All native source files,
manifests, listings, progress records, retirement markers and the reference proof
remain byte-identical. Every migrated context and final checkpoint is present
in its old journal. All 24 replays perform zero graph work and reclaim zero
additional bytes; the completed coordinator also resumes without score work.

A fresh native 3×3 workflow also completes its census, preparation, packed
workers, ingestion, independent verification and transport retirement. All
53,559 rooted states verify, with root value −3, and its 24 completed checkpoints
total 24,960 bytes. The resulting 365,981-byte pack is byte-identical to the
earlier reference. This is small-scale integration evidence, not a full-board
throughput forecast.

The final implementation passes all 218 workspace release tests and four
focused debug recovery tests, with workspace Clippy and formatting checks.
The local record distinguishes
the preserved prototype from the final replay/export checks and validation.

Migration and fresh-workflow timing use the preserved implementation before
the final replay-directory resync. The final binary separately rechecks all
24 migrated layers and reexports and independently verifies the fresh source,
retaining the same checkpoint and reference-proof hashes.

The local measurement record
retains commands, hashes, raw reports, resource observations and test scope.
No full 5×5 solve or census is launched. This bounds preparation metadata after
completion; it does not reduce the persistent game quotient or its row payload,
and it does not establish a smaller full-solve storage estimate or stronger play.
