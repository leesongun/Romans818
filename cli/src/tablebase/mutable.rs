use crate::Result;
use shark_engine::{
    BoardSize,
    topology::{Graph, capture::Normalization},
};
use shark_store::{MutableLimits, MutableOpenLimits, MutableStatus, Phase, ShardedPositionStore};
use std::{path::PathBuf, time::Duration};
const HELP: &str = "Mutable graph shards with cross-file redo recovery

  shark tablebase build-mutable-shards DIRECTORY [--size 2] [budgets]
  shark tablebase status-mutable-shards DIRECTORY [--json]
  shark tablebase verify-mutable-shards DIRECTORY [budgets]
  shark tablebase probe-mutable-shards DIRECTORY [--drawn HEX] [--size N] [--json]
  shark tablebase restart-mutable-solving DIRECTORY [--from-verified] [--json]

  --size N             Boxes per side, 1..5 (new source default 2)
  --drawn HEX          Root mask (new default 0); probe defaults to saved root
  --partition-bits N   Fixed hash prefixes, 0..16 (new source default 4)
  --hash-bits N        Collision diagnostic, 0..64 (new source default 64)
  --plain-graphs       Disable capture-prefix normalization for a new source
  --capture-prefixes   Use exact capture-prefix normalization (default)
  --cache-mb N         Aggregate control + shard caches (default 16)
  --open-shards N      Open shard cache cap, 1..64 (default 4)
  --shard-mb N         Hard cap for each shard database file (default 1024)
  --control-mb N       Hard control-database file cap (default 1024)
  --canonical-branches N  Labeling allowance (default 256)
  --max-states N       Census row cap (default 1000000)
  --max-work N         Graph operations this call (default 10000)
  --max-transitions N  Graph actions this call (default 500000)
  --batch-states N     Source rows per journal, 1..4096 (default 64)
  --apply-shards N     Shard redo targets this call; 0 prepares only (default 64)
  --journal-mb N       Journal logical-byte cap, at most 16 MiB (default 16)
  --shard-rows N       Row cap per shard (default 100000000)
  --time-ms N          Cooperative time cap (default 2000)
  --no-time-limit      Remove time cap; other caps remain
  --census-only        Stop at the solving phase
  --from-verified      Retain committed verifier prefix during score recovery

Rerun bounded build commands to resume. Cache budgets need at least 1 MiB per
open shard plus control. Shards are routed by edge layer and fixed hash prefix;
full reconstructed graph identities resolve collisions. Redo targets commit
before the global cursor; a pending batch cannot supply exact values. File
caps reject growth before it happens; raise a cap and reopen after a quota error.
Final independent verification gates exact reads. pack-mutable-shards exports
one standard pack; shard-mutable-store and extend-mutable-shards publish shared
catalogs. Packed-worker/coordinator source adapters remain separate work.
No full 5x5 job starts without an explicit root.
";
fn mib(s: &str) -> Result<u64> {
    Ok(s.parse::<u64>()?
        .checked_mul(1 << 20)
        .filter(|n| *n > 0)
        .ok_or("invalid MiB cap")?)
}
fn status(s: &MutableStatus, extra: &str) {
    println!(
        "{{\"backend\":\"mutable-position-shards-v1\",\"phase\":\"{}\",\"complete\":{},\"checkpoint_retained\":true,\"solve_epoch\":\"{}\",\"states\":\"{}\",\"expanded\":\"{}\",\"solved\":\"{}\",\"verified\":\"{}\",\"transitions\":\"{}\",\"root_future_margin\":{},\"partition_bits\":{},\"shards\":\"{}\",\"pending\":{},\"pending_targets\":\"{}\",\"pending_writes\":\"{}\",\"journal_bytes\":{},\"cache_bytes\":{},\"max_open_shards\":{},\"peak_open_shards\":{},\"shard_file_cap\":{},\"control_file_bytes\":{},\"max_record_bytes\":{}{extra}}}",
        s.source.phase,
        s.source.phase == Phase::Complete && !s.pending,
        s.source.solve_epoch,
        s.source.states,
        s.source.expanded,
        s.source.solved,
        s.source.verified,
        s.source.transitions,
        s.source
            .root_future_margin
            .map_or("null".to_owned(), |v| v.to_string()),
        s.partition_bits,
        s.shards,
        s.pending,
        s.pending_targets,
        s.pending_writes,
        s.journal_bytes,
        s.source.cache_bytes,
        s.max_open_shards,
        s.peak_open_shards,
        s.shard_file_cap,
        s.source.file_bytes,
        s.max_record_bytes
    );
}
pub fn run(args: &[String]) -> Result<()> {
    if args.iter().any(|s| s == "--help" || s == "-h") {
        println!("{HELP}");
        return Ok(());
    }
    let command = args.first().ok_or("missing mutable command")?;
    let mut path = None;
    let mut size = None;
    let mut drawn = None;
    let mut bits = None;
    let mut hash = None;
    let mut normalization = None;
    let mut open = MutableOpenLimits::default();
    let mut limits = MutableLimits::default();
    let (mut json, mut census, mut from_verified) = (false, false, false);
    let mut it = args.iter().skip(1);
    while let Some(arg) = it.next() {
        let mut value = || {
            it.next()
                .map(String::as_str)
                .ok_or_else(|| format!("missing {arg} value"))
        };
        match arg.as_str() {
            "--json" => json = true,
            "--size" => size = Some(BoardSize::new(value()?.parse()?)?),
            "--drawn" => drawn = Some(u64::from_str_radix(value()?.trim_start_matches("0x"), 16)?),
            "--partition-bits" => bits = Some(value()?.parse::<u8>()?),
            "--hash-bits" => hash = Some(value()?.parse::<u8>()?),
            "--plain-graphs" => normalization = Some(Normalization::None),
            "--capture-prefixes" => normalization = Some(Normalization::CapturePrefixes),
            "--cache-mb" => open.cache_bytes = usize::try_from(mib(value()?)?)?,
            "--open-shards" => open.open_shards = value()?.parse()?,
            "--shard-mb" => open.shard_file_bytes = mib(value()?)?,
            "--control-mb" => open.control_file_bytes = mib(value()?)?,
            "--canonical-branches" => open.canonical_branches = value()?.parse()?,
            "--max-states" => limits.work.states = value()?.parse()?,
            "--max-work" => limits.work.work = value()?.parse()?,
            "--max-transitions" => limits.work.transitions = value()?.parse()?,
            "--batch-states" => limits.work.batch_states = value()?.parse()?,
            "--apply-shards" => limits.apply_shards = value()?.parse()?,
            "--journal-mb" => limits.journal_bytes = mib(value()?)?,
            "--shard-rows" => limits.shard_rows = value()?.parse()?,
            "--time-ms" => limits.work.time = Some(Duration::from_millis(value()?.parse()?)),
            "--no-time-limit" => limits.work.time = None,
            "--census-only" => census = true,
            "--from-verified" => from_verified = true,
            _ if !arg.starts_with('-') && path.is_none() => path = Some(PathBuf::from(arg)),
            _ => return Err(format!("unknown mutable argument {arg}").into()),
        }
    }
    let path = path.ok_or("mutable command requires a directory")?;
    let building = command == "build-mutable-shards";
    let mut source = if path.try_exists()? {
        ShardedPositionStore::open(&path, open)?
    } else if building {
        ShardedPositionStore::create_with_hash_bits(
            &path,
            size.unwrap_or(BoardSize::new(2)?),
            drawn.unwrap_or(0),
            normalization.unwrap_or(Normalization::CapturePrefixes),
            bits.unwrap_or(4),
            hash.unwrap_or(64),
            open,
        )?
    } else {
        return Err("mutable store directory does not exist".into());
    };
    if command != "probe-mutable-shards"
        && (size.is_some_and(|s| s != source.board_size())
            || drawn.is_some_and(|d| d != source.root_drawn()))
        || bits.is_some_and(|b| b != source.partition_bits())
        || hash.is_some_and(|h| h != source.hash_bits())
        || normalization.is_some_and(|n| n != source.normalization())
    {
        return Err("requested root/routing disagrees with mutable store".into());
    }
    if building && open.canonical_branches > source.labeling_limit() {
        source.raise_labeling_limit(open.canonical_branches)?;
    }
    if command == "probe-mutable-shards" {
        let probe = source.probe(Graph::from_drawn(
            size.unwrap_or(source.board_size()),
            drawn.unwrap_or(source.root_drawn()),
        )?)?;
        if json {
            println!(
                "{{\"covered\":{},\"exact\":{},\"value\":{},\"best_action\":{}}}",
                probe.is_some(),
                probe.is_some(),
                probe
                    .as_ref()
                    .map_or("null".into(), |p| p.value.to_string()),
                probe
                    .and_then(|p| p.best)
                    .map_or("null".into(), |m| m.code().to_string())
            );
        } else {
            println!("{probe:?}");
        }
        return Ok(());
    }
    if command == "restart-mutable-solving" {
        let s = source.restart_solving(from_verified)?;
        if json {
            status(&s, "")
        } else {
            println!("Mutable score recovery: epoch {}.", s.source.solve_epoch);
        }
        return Ok(());
    }
    if command == "status-mutable-shards" {
        let s = source.status()?;
        if json {
            status(&s, "")
        } else {
            println!(
                "Mutable {}: {} graphs across {} shards; pending {}.",
                s.source.phase, s.source.states, s.shards, s.pending
            );
        }
        return Ok(());
    }
    if command == "verify-mutable-shards" {
        source.restart_verification()?;
    }
    let report = if census {
        source.census(limits)?
    } else {
        source.run(limits)?
    };
    if json {
        status(
            &report.status,
            &format!(
                ",\"stop\":\"{}\",\"work\":\"{}\",\"applied_shards\":\"{}\",\"committed_source_rows\":\"{}\",\"elapsed_seconds\":{}",
                report.stopped,
                report.work,
                report.applied_shards,
                report.committed_source_rows,
                report.elapsed.as_secs_f64()
            ),
        );
    } else {
        println!(
            "Mutable {}: {} graphs, {} shards; {}.",
            report.status.source.phase,
            report.status.source.states,
            report.status.shards,
            report.stopped
        );
    }
    if report.stopped == shark_store::Stop::Complete
        || census && report.stopped == shark_store::Stop::PhaseBoundary
    {
        Ok(())
    } else {
        Err(format!(
            "mutable work stopped: {}; checkpoint retained",
            report.stopped
        )
        .into())
    }
}
