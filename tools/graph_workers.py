#!/usr/bin/env python3
"""Bounded local graph-job coordinator. Defaults to the complete 2x2 game.

The Rust commands own the proof/checkpoint rules. This runner schedules only a
bounded window of subprocesses, ingests in source order, and resumes receipts.
"""
import argparse
from collections import deque
from concurrent.futures import ThreadPoolExecutor
import json
from itertools import islice
import os
from pathlib import Path
import re
import subprocess
import sys
import time
from threading import Lock


def atomic_json(path, value):
    pending = path.with_name(path.name + '.pending')
    with pending.open('w') as stream:
        json.dump(value, stream, indent=2)
        stream.write('\n')
        stream.flush()
        os.fsync(stream.fileno())
    pending.replace(path)
    if os.name != 'nt':
        descriptor = os.open(path.parent, os.O_RDONLY)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)


def claim(stream):
    if os.name == 'nt':
        import msvcrt
        stream.seek(0)
        if not stream.read(1):
            stream.write(b'0')
            stream.flush()
        stream.seek(0)
        msvcrt.locking(stream.fileno(), msvcrt.LK_NBLCK, 1)
    else:
        import fcntl
        fcntl.flock(stream.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)


class Coordinator:
    def __init__(self, args):
        self.args = args
        self.root = args.work_dir.resolve()
        self.binary = args.binary.resolve()
        self.native = False
        self.source = self.root / 'source.r818db'
        self.catalog = self.root / 'lower.r818gs'
        self.jobroot = self.root
        self.epoch = 0
        self.started = time.monotonic()
        self.deadline = self.started + args.max_seconds
        self.layers = []
        self.layer_seconds = {}
        self.prepared_states = self.prepared_index_bytes = 0
        self.reclaimed_preparation_journal_bytes = 0
        self.snapshot = None
        self.snapshot_edges = None
        self.snapshot_layers = []
        self.worker_states = self.worker_cuts = self.applied = 0
        self.retired_files = self.retired_bytes = 0
        self.command_seconds = {}
        self.command_counts = {}
        self.command_lock = Lock()

    def remaining(self):
        remaining = self.deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError('coordinator invocation reached --max-seconds; checkpoints retained')
        return remaining

    def command(self, arguments, checkpoint=False):
        timeout = self.remaining()
        started = time.monotonic()
        try:
            child = subprocess.run([str(self.binary), 'tablebase', *map(str, arguments)],
                                   capture_output=True, text=True, timeout=timeout)
        except subprocess.TimeoutExpired as error:
            raise TimeoutError('command exceeded coordinator deadline; durable checkpoints retained') from error
        finally:
            with self.command_lock:
                name = arguments[0]
                self.command_seconds[name] = self.command_seconds.get(name, 0.0) + time.monotonic() - started
                self.command_counts[name] = self.command_counts.get(name, 0) + 1
        if child.returncode and checkpoint:
            try:
                report = json.loads(child.stdout)
                if report.get('checkpoint_retained') and not report.get('complete'):
                    return report
            except (ValueError, TypeError):
                pass
        if child.returncode:
            raise RuntimeError(f'{arguments[0]} failed: {child.stderr.strip()} {child.stdout.strip()}')
        return json.loads(child.stdout)

    def source_command(self, name):
        if not self.native:
            return name
        return {'status-position-store': 'status-mutable-shards',
                'build-position-store': 'build-mutable-shards',
                'prepare-position-stream': 'prepare-mutable-stream',
                'ingest-position-bundle': 'ingest-mutable-bundle',
                'retire-position-bundle': 'retire-mutable-bundle',
                'retire-position-job': 'retire-mutable-job',
                'extend-position-shards': 'extend-mutable-shards'}[name]

    def source_open_flags(self):
        if not self.native:
            return []
        a = self.args
        return ['--open-shards', a.source_open_shards, '--shard-mb', a.source_shard_mb,
                '--control-mb', a.source_control_mb]

    def source_redo_flags(self):
        if not self.native:
            return []
        return ['--apply-shards', self.args.source_apply_shards, '--journal-mb', self.args.source_journal_mb]

    def flags(self, work=None, source=False):
        a = self.args
        milliseconds = min(a.step_time_ms, max(1, int(self.remaining() * 1000)))
        return ['--max-states', a.max_states, '--max-work', a.max_work if work is None else work,
                '--max-transitions', a.max_transitions, '--time-ms', milliseconds,
                '--cache-mb', a.source_cache_mb if source and self.native else a.cache_mb,
                '--canonical-branches', a.canonical_branches, '--json',
                *(self.source_open_flags() if source else [])]

    def status(self):
        return self.command([self.source_command('status-position-store'), self.source,
                             '--cache-mb', self.args.source_cache_mb if self.native else self.args.cache_mb,
                             '--canonical-branches', self.args.canonical_branches, '--json', *self.source_open_flags()])

    def select_epoch(self, state):
        self.epoch = int(state.get('solve_epoch', '0'))
        if not 0 <= self.epoch < 1 << 64:
            raise RuntimeError('invalid source solve epoch')
        self.jobroot = self.root if not self.epoch else self.root / f'epoch-{self.epoch:016x}'
        self.jobroot.mkdir(parents=True, exist_ok=True)
        self.catalog = self.jobroot / 'lower.r818gs'
        if self.args.reuse_snapshot and self.catalog.resolve() == self.args.reuse_snapshot.resolve():
            self.catalog = self.jobroot / 'continued-lower.r818gs'

    def package(self):
        pending = self.jobroot / 'preparing'
        if not pending.exists():
            for path in sorted(self.jobroot.glob('layer-[0-9][0-9]')):
                progress = self.jobroot / (path.name + '.progress.json')
                if not progress.exists() or not json.loads(progress.read_text())['complete']:
                    return path
            packed = self.args.job_layout == 'packed'
            if packed:
                self.prepare(pending)
            else:
                self.command(['prepare-position-jobs', self.source, '--output', pending,
                              '--task-states', self.args.task_states, '--max-tasks', self.args.max_tasks,
                              '--shard-bits', self.args.shard_bits,
                              '--max-artifact-mb', self.args.max_artifact_mb, *self.flags()])
        manifest = json.loads((pending / 'manifest.json').read_text())
        layer = manifest['layer']
        if manifest['backend'] not in ['position-jobs-v1', 'position-jobs-v2', 'position-job-bundles-v1', 'position-job-stream-v1'] or not 0 <= layer <= 60 \
                or int(manifest.get('solve_epoch', '0')) != self.epoch:
            raise RuntimeError('invalid prepared package manifest')
        destination = self.jobroot / f'layer-{layer:02d}'
        if destination.exists():
            raise RuntimeError(f'prepared layer conflicts with {destination}; inspect the retained packages')
        pending.rename(destination)
        return destination

    def prepare(self, package):
        report = self.command([self.source_command('prepare-position-stream'), self.source, '--output', package,
                               '--task-states', self.args.task_states, '--max-tasks', self.args.max_tasks,
                               '--shard-bits', self.args.shard_bits, '--bundle-mb', self.args.bundle_mb,
                               '--index-scratch-mb', self.args.index_scratch_mb,
                               '--seal-copy-mb', self.args.seal_copy_mb, '--batch-states', self.args.batch_states,
                               '--max-artifact-mb', self.args.max_artifact_mb,
                               *self.flags(self.args.prepare_work, source=True)], checkpoint=True)
        self.prepared_states += int(report['newly_prepared'])
        self.prepared_index_bytes += int(report['copied_index_bytes'])
        self.reclaimed_preparation_journal_bytes += int(report.get('reclaimed_journal_bytes', 0))
        if not report['complete'] and (report['stop'] not in ['work_budget', 'time_limit', 'io_budget'] or not report['progressed']):
            raise RuntimeError(f'preparation made no resumable progress: {report}')
        return json.loads((package / 'manifest.json').read_text())

    def solve(self, package, relative, layer, inputs, packed):
        target = self.jobroot / ('results-' + package.name) / Path(relative).with_suffix('.r818resultdb' if packed else '.r818result')
        if target.exists() and not packed:
            # Ingestion preflights checksums, exact job binding and the receipt.
            return package / relative, target, None
        target.parent.mkdir(parents=True, exist_ok=True)
        if packed:
            states = cuts = 0
            while True:
                report = self.command(['solve-position-bundle', package / relative, '--output', target,
                                       '--open-parts', self.args.open_parts,
                                       '--max-result-data-mb', self.args.max_result_data_mb,
                                       '--batch-states', self.args.batch_states, *inputs, *self.flags(self.args.worker_work)], checkpoint=True)
                states += int(report['computed'])
                cuts += int(report['transitions'])
                if report['complete']:
                    return package / relative, target, {'states': str(states), 'transitions': str(cuts)}
                if report['stop'] not in ['work_budget', 'time_limit'] or int(report['computed']) == 0:
                    raise RuntimeError(f'packed worker made no resumable progress: {report}')
        report = self.command(['solve-position-job', package / relative, '--output', target,
                               '--open-parts', self.args.open_parts,
                               '--max-artifact-mb', self.args.max_artifact_mb, *inputs, *self.flags()])
        return package / relative, target, report

    def retire_prefix(self, package, manifest, progress, progress_path):
        """Only the prefix already committed to coordinator progress is eligible.

        Rust rechecks the authoritative source receipts. The separate retirement
        cursor avoids resweeping a consumed prefix and resumes a partial unlink.
        """
        if not self.args.retire_jobs:
            return
        backend = manifest['backend']
        packed = backend in ['position-job-bundles-v1', 'position-job-stream-v1']
        if backend not in ['position-jobs-v1', 'position-jobs-v2', 'position-job-bundles-v1', 'position-job-stream-v1']:
            raise RuntimeError('unknown retirement package layout')
        count = int(manifest['volumes'] if packed else manifest['jobs'])
        next_index, retired = progress['next_index'], progress.get('retired_index', 0)
        if (progress['generation'] != manifest['generation']
                or int(manifest.get('solve_epoch', '0')) != self.epoch
                or not 0 <= retired <= next_index <= count <= self.args.max_tasks):
            raise RuntimeError('retirement progress disagrees with its package')
        if retired == next_index:
            return
        # Native listings use fixed ASCII records, including their newline.
        width = 26 if packed else 30
        pattern = r'[0-9a-f]{16}\.r818jobs' if packed else r'[0-9a-f]{4}/[0-9a-f]{16}\.r818job'
        with (package / ('volumes.txt' if packed else 'jobs.txt')).open('rb') as listing:
            listing.seek(retired * width)
            for index in range(retired, next_index):
                line = listing.read(width)
                relative = line.decode('ascii').rstrip('\n')
                if (len(line) != width or not line.endswith(b'\n')
                        or not re.fullmatch(pattern, relative)
                        or int(Path(relative).stem, 16) != index):
                    raise RuntimeError('invalid retirement listing prefix')
                result = self.jobroot / ('results-' + package.name) / Path(relative).with_suffix('.r818resultdb' if packed else '.r818result')
                milliseconds = min(self.args.step_time_ms, max(1, int(self.remaining() * 1000)))
                report = self.command([self.source_command('retire-position-bundle' if packed else 'retire-position-job'), self.source,
                                       '--job', package / relative, '--result', result,
                                       '--cache-mb', self.args.source_cache_mb if self.native else self.args.cache_mb,
                                       '--canonical-branches', self.args.canonical_branches,
                                       '--time-ms', milliseconds, '--json', *self.source_open_flags()])
                if not report['complete']:
                    raise RuntimeError('retirement did not complete; marker retained')
                self.retired_files += int(report['removed_files'])
                self.retired_bytes += int(report['removed_bytes'])
                progress['retired_index'] = index + 1
                atomic_json(progress_path, progress)

    def retire_consumed(self):
        if not self.args.retire_jobs:
            return
        for package in sorted(self.jobroot.glob('layer-[0-9][0-9]')):
            self.remaining()
            progress_path = self.jobroot / (package.name + '.progress.json')
            if progress_path.exists():
                manifest = json.loads((package / 'manifest.json').read_text())
                progress = json.loads(progress_path.read_text())
                self.retire_prefix(package, manifest, progress, progress_path)

    def run_layer(self, package):
        started = time.monotonic()
        manifest = json.loads((package / 'manifest.json').read_text())
        streaming = manifest['backend'] == 'position-job-stream-v1'
        packed = streaming or manifest['backend'] == 'position-job-bundles-v1'
        layer, tasks = manifest['layer'], int(manifest['jobs'])
        count = int(manifest['volumes']) if packed else tasks
        if manifest['backend'] not in ['position-jobs-v1', 'position-jobs-v2', 'position-job-bundles-v1', 'position-job-stream-v1'] or not 0 <= layer <= 60 \
                or not (0 if streaming else 1) <= count <= tasks <= self.args.max_tasks or int(manifest.get('solve_epoch', '0')) != self.epoch:
            raise RuntimeError('invalid package scope or task count')
        progress_path = self.jobroot / (package.name + '.progress.json')
        progress = json.loads(progress_path.read_text()) if progress_path.exists() else {
            'generation': manifest['generation'], 'next_index': 0, 'complete': False}
        if progress['generation'] != manifest['generation'] or not 0 <= progress['next_index'] <= count:
            raise RuntimeError('package progress disagrees with its generation or count')
        self.retire_prefix(package, manifest, progress, progress_path)
        if streaming and not manifest['complete'] and progress['next_index'] == count:
            manifest = self.prepare(package)
            count, tasks = int(manifest['volumes']), int(manifest['jobs'])
        inputs = []
        if layer and count > progress['next_index'] and self.args.reuse_snapshot:
            if self.snapshot_edges is None:
                self.snapshot = self.args.reuse_snapshot.resolve(strict=True)
                info = self.command(['status-shards', self.snapshot,
                                     '--cache-mb', self.args.cache_mb,
                                     '--open-parts', self.args.open_parts,
                                     '--canonical-branches', self.args.canonical_branches, '--json'])
                self.snapshot_edges = info['max_edges']
            if self.snapshot_edges >= layer - 1:
                inputs = ['--graph-shards', self.snapshot, '--reuse-snapshot']
                self.snapshot_layers.append(layer)
        if layer and count > progress['next_index'] and not inputs:
            self.command([self.source_command('extend-position-shards'), self.source, '--output', self.catalog,
                          '--max-remaining', layer - 1, '--shard-bits', self.args.shard_bits,
                          '--max-part-states', self.args.max_states, '--sort-mb', self.args.sort_mb,
                          '--scratch-mb', self.args.scratch_mb,
                          '--max-artifact-mb', self.args.max_artifact_mb, *self.flags(source=True)])
            inputs = ['--graph-shards', self.catalog]
        print(f'Layer {layer}: {count} jobs; resume index {progress["next_index"]}; workers {self.args.workers}', file=sys.stderr)
        with (package / ('volumes.txt' if packed else 'jobs.txt')).open() as listing, ThreadPoolExecutor(max_workers=self.args.workers) as pool:
            pending = deque()
            # Streaming listings can have an unpublished append after a crash;
            # the manifest exposes only the committed prefix.
            entries = enumerate(islice(listing, count) if streaming else listing)

            def launch():
                self.remaining()
                try:
                    index, line = next(entries)
                except StopIteration:
                    return False
                relative = line.strip()
                pattern = r'[0-9a-f]{16}\.r818jobs' if packed else r'[0-9a-f]{4}/[0-9a-f]{16}\.r818job'
                if index >= count or not re.fullmatch(pattern, relative):
                    raise RuntimeError('invalid job index entry')
                if int(Path(relative).stem, 16) != index:
                    raise RuntimeError('job index ordinals are not consecutive')
                if index < progress['next_index']:
                    return True
                self.remaining()
                pending.append((index, pool.submit(self.solve, package, relative, layer, inputs, packed)))
                return True

            exhausted = False
            while not exhausted or pending:
                while not exhausted and len(pending) < self.args.workers:
                    exhausted = not launch()
                if not pending:
                    break
                index, future = pending.popleft()
                job, result, report = future.result()
                if report:
                    self.worker_states += int(report['states'])
                    self.worker_cuts += int(report['transitions'])
                while True:
                    ingested = self.command([self.source_command('ingest-position-bundle') if packed else 'ingest-position-job', self.source,
                                             '--job', job, '--result', result,
                                             '--batch-states', self.args.batch_states, *self.source_redo_flags(),
                                             *self.flags(self.args.ingest_work if packed else None, source=True)], checkpoint=packed)
                    self.applied += int(ingested['applied'])
                    complete = ingested['complete'] if packed else ingested['job_complete']
                    if complete:
                        break
                    if (not packed or ingested['stop'] not in (['work_budget', 'time_limit', 'io_budget'] if self.native else ['work_budget', 'time_limit'])
                            or not (int(ingested['applied']) > 0 or self.native and
                                    (int(ingested.get('applied_shards', 0)) > 0 or int(ingested.get('work', 0)) > 0 and ingested.get('pending')))):
                        raise RuntimeError('ingestion made no resumable progress')
                progress['next_index'] = index + 1
                atomic_json(progress_path, progress)
                self.retire_prefix(package, manifest, progress, progress_path)
            if progress['next_index'] != count:
                raise RuntimeError('job index count does not match its manifest')
        progress['complete'] = not streaming or manifest['complete']
        if streaming and not progress['complete']:
            manifest = self.prepare(package)
            tasks = int(manifest['jobs'])
            progress['complete'] = manifest['complete'] and progress['next_index'] == int(manifest['volumes'])
        atomic_json(progress_path, progress)
        timing_key = (self.epoch, layer)
        self.layer_seconds[timing_key] = self.layer_seconds.get(timing_key, 0.0) + time.monotonic() - started
        if progress['complete']:
            self.layers.append({'layer': layer, 'jobs': tasks, 'volumes': int(manifest['volumes']) if packed else 0, 'states': manifest['states'],
                                'elapsed_seconds_this_run': self.layer_seconds.pop(timing_key)})

    def run(self):
        config_path = self.root / 'coordinator.json'
        config = json.loads(config_path.read_text()) if config_path.exists() else {
            'size': self.args.size or 2, 'drawn': self.args.drawn or '0'}
        selected = self.args.source_backend or config.get('source_backend', 'position-store')
        if selected not in ['position-store', 'mutable-shards']:
            raise RuntimeError('unknown source backend in coordinator.json')
        if config_path.exists() and selected != config.get('source_backend', 'position-store'):
            raise RuntimeError('source backend disagrees with coordinator.json')
        self.native = selected == 'mutable-shards'
        if self.native:
            if self.args.job_layout != 'packed':
                raise RuntimeError('native source requires packed jobs')
            if self.args.source_cache_mb < self.args.source_open_shards + 1:
                raise RuntimeError('native source cache needs at least 1 MiB per shard plus control')
            partition = config.get('source_partition_bits', self.args.source_partition_bits if self.args.source_partition_bits is not None else 4)
            if type(partition) is not int or not 0 <= partition <= 16:
                raise RuntimeError('invalid native source routing in coordinator.json')
            if self.args.source_partition_bits is not None and self.args.source_partition_bits != partition:
                raise RuntimeError('native source routing disagrees with coordinator.json')
            config.update(source_backend=selected, source_partition_bits=partition)
            self.source = self.root / 'source.r818md'
        if (self.args.size is not None and config['size'] != self.args.size
                or self.args.drawn is not None and int(config['drawn'], 16) != int(self.args.drawn, 16)):
            raise RuntimeError('requested board disagrees with coordinator.json')
        if not config_path.exists():
            if self.source.exists():
                raise RuntimeError('source exists without coordinator.json; inspect it before adopting this workspace')
            atomic_json(config_path, config)
        if not self.source.exists() or self.status()['phase'] == 'census':
            self.command([self.source_command('build-position-store'), self.source, '--size', config['size'], '--drawn', config['drawn'],
                          *(['--partition-bits', config['source_partition_bits']] if self.native else []),
                          '--census-only', *self.source_redo_flags(), *self.flags(source=True)])
        while True:
            state = self.status()
            self.select_epoch(state)
            self.retire_consumed()
            if state['complete']:
                return {'complete': True, 'source': state}
            if state['phase'] == 'verify':
                self.command([self.source_command('build-position-store'), self.source, *self.source_redo_flags(), *self.flags(source=True)])
            elif state['phase'] == 'solve':
                self.run_layer(self.package())
            else:
                raise RuntimeError(f'unexpected source phase {state["phase"]}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--work-dir', type=Path, required=True)
    parser.add_argument('--binary', type=Path, default=Path(__file__).resolve().parents[1] / 'target/release/shark')
    parser.add_argument('--size', type=int, choices=range(1, 6))
    parser.add_argument('--drawn', help='hex edge mask; defaults to zero for a new source')
    parser.add_argument('--reuse-snapshot', type=Path,
                        help='reuse an earlier closed immutable catalog for covered layers; workers recompute parents')
    parser.add_argument('--source-backend', choices=['position-store', 'mutable-shards'],
                        help='source layout for a new workspace; resumes the saved layout when omitted')
    parser.add_argument('--source-partition-bits', type=int, choices=range(17),
                        help='native input routing for a new source, default 4; fixed on resume')
    parser.add_argument('--job-layout', choices=['packed', 'files'], default='packed')
    parser.add_argument('--retire-jobs', action='store_true',
                        help='retire fully ingested input/result files using durable source receipts; keep census and verification')
    parser.add_argument('--worker-work', type=int, help='packed worker rows per step; defaults to --max-work')
    parser.add_argument('--ingest-work', type=int, help='packed ingestion rows per step; defaults to --max-work')
    parser.add_argument('--prepare-work', type=int, help='preparation rows per step; defaults to --max-work')
    defaults = {'source-cache-mb': 16, 'source-open-shards': 4, 'source-shard-mb': 1024, 'source-control-mb': 1024,
                'source-apply-shards': 64, 'source-journal-mb': 16, 'workers': 2, 'max-seconds': 60, 'step-time-ms': 2000, 'max-states': 1000000,
                'max-work': 10000, 'max-transitions': 500000, 'task-states': 100000,
                'max-tasks': 10000, 'cache-mb': 16, 'open-parts': 8, 'sort-mb': 4,
                'scratch-mb': 256, 'max-artifact-mb': 1024, 'canonical-branches': 256, 'batch-states': 64,
                'bundle-mb': 256, 'index-scratch-mb': 64, 'max-result-data-mb': 1024, 'seal-copy-mb': 16}
    for name, default in defaults.items():
        parser.add_argument('--' + name, type=int, default=default)
    parser.add_argument('--shard-bits', type=int, default=4, choices=range(17))
    args = parser.parse_args()
    if any(n is not None and n <= 0 for n in [args.worker_work, args.ingest_work, args.prepare_work]):
        parser.error('worker/ingestion step work must be positive')
    if any(getattr(args, name.replace('-', '_')) <= 0 for name in defaults):
        parser.error('all resource limits must be positive')
    if args.workers > 64 or args.open_parts > 64 or args.batch_states > 4096 or not 1 <= args.cache_mb <= 1024:
        parser.error('workers/open parts must be 1..64, cache 1..1024 MiB and batches 1..4096')
    if not 1 <= args.source_open_shards <= 64 or not 2 <= args.source_cache_mb <= 1024 or not 1 <= args.source_journal_mb <= 16:
        parser.error('native source needs 1..64 shards, 2..1024 MiB cache and 1..16 MiB journal')
    if args.drawn is not None:
        try:
            if int(args.drawn, 16) < 0:
                raise ValueError()
        except ValueError:
            parser.error('--drawn must be a nonnegative hex mask')
    args.work_dir.mkdir(parents=True, exist_ok=True)
    coordinator = Coordinator(args)
    with (coordinator.root / '.coordinator.lock').open('a+b') as lock:
        try:
            claim(lock)
        except OSError:
            parser.error('another coordinator owns this workspace')
        try:
            report = coordinator.run()
        except (RuntimeError, TimeoutError, OSError, ValueError, KeyError) as error:
            report = {'complete': False, 'error': str(error), 'checkpoints_retained': True}
        report.update({'elapsed_seconds': time.monotonic() - coordinator.started,
                       'solve_epoch': str(coordinator.epoch),
                       'source_backend': 'mutable-shards' if coordinator.native else 'position-store',
                       'prepared_states_this_run': str(coordinator.prepared_states),
                       'prepared_index_bytes_this_run': str(coordinator.prepared_index_bytes),
                       'reclaimed_preparation_journal_bytes_this_run': str(coordinator.reclaimed_preparation_journal_bytes),
                       'retire_jobs': args.retire_jobs,
                       'retired_files_this_run': str(coordinator.retired_files),
                       'retired_logical_bytes_this_run': str(coordinator.retired_bytes),
                       'reused_snapshot_layers_this_run': coordinator.snapshot_layers,
                       'workers': args.workers, 'layers_this_run': coordinator.layers,
                       'observed_worker_states_this_run': str(coordinator.worker_states),
                       'observed_worker_cuts_this_run': str(coordinator.worker_cuts),
                       'command_seconds_sum_this_run': coordinator.command_seconds,
                       'command_counts_this_run': coordinator.command_counts,
                       'applied_states_this_run': str(coordinator.applied)})
        atomic_json(coordinator.root / 'report.json', report)
        print(json.dumps(report))
        return 0 if report['complete'] else 1


if __name__ == '__main__':
    sys.exit(main())
