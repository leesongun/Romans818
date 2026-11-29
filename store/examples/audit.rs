//! Bounded differential values/actions against an independently loaded table.
//! Missing external-store coverage is counted, not silently treated as a value.
use shark_engine::{
    BoardSize,
    topology::{
        Graph,
        census::{ExactGraphSource, ReducedTable},
        packed::LoadLimits,
    },
};
use shark_store::{
    MutableOpenLimits, OpenLimits, PositionStore, ShardedPositionStore, Store,
    pack::sharded::{ShardOpenLimits, ShardedPack},
    pack::{Pack, PackOpenLimits},
};
use std::{
    env,
    time::{Duration, Instant},
};

fn main() -> shark_store::Result<()> {
    let mut args = env::args().skip(1);
    let Some(database) = args.next() else {
        return Err(
            "audit SOURCE REFERENCE [--pack | --positions | --shards | --mutable-shards] [--size 3] [--samples 10000] [--seed 818] [--time-ms 10000] [--mutable-cache-mb 33] [--mutable-open-shards 32]"
                .into(),
        );
    };
    let reference = args
        .next()
        .ok_or("audit needs a verified packed reference")?;
    let mut size = BoardSize::new(3)?;
    let mut samples = 10000u64;
    let mut seed = 818u64;
    let mut milliseconds = 10000u64;
    let mut use_pack = false;
    let mut use_positions = false;
    let mut use_shards = false;
    let mut use_mutable_shards = false;
    let mut mutable_cache = None;
    let mut mutable_handles = None;
    while let Some(arg) = args.next() {
        if arg == "--pack" {
            use_pack = true;
            continue;
        }
        if arg == "--positions" {
            use_positions = true;
            continue;
        }
        if arg == "--shards" {
            use_shards = true;
            continue;
        }
        if arg == "--mutable-shards" {
            use_mutable_shards = true;
            continue;
        }
        let value = args.next().ok_or("missing audit option value")?;
        match arg.as_str() {
            "--size" => size = BoardSize::new(value.parse()?)?,
            "--samples" => samples = value.parse()?,
            "--seed" => seed = value.parse()?,
            "--time-ms" => milliseconds = value.parse()?,
            "--mutable-cache-mb" => {
                mutable_cache = Some(
                    value
                        .parse::<usize>()?
                        .checked_mul(1 << 20)
                        .ok_or("cache size overflow")?,
                );
            }
            "--mutable-open-shards" => mutable_handles = Some(value.parse::<usize>()?),
            _ => return Err(format!("unknown audit option {arg}").into()),
        }
    }
    if [use_pack, use_positions, use_shards, use_mutable_shards]
        .into_iter()
        .filter(|v| *v)
        .count()
        > 1
    {
        return Err("choose one source kind".into());
    }
    if !use_mutable_shards && (mutable_cache.is_some() || mutable_handles.is_some()) {
        return Err("mutable cache options require --mutable-shards".into());
    }
    if samples > 100000 || milliseconds > 30000 || size.side() > 3 {
        return Err("audit is capped at 100000 samples, 30000 ms, and size 3".into());
    }
    let started = Instant::now();
    let budget = Duration::from_millis(milliseconds);
    let database: Box<dyn ExactGraphSource> = if use_mutable_shards {
        Box::new(ShardedPositionStore::open(
            database,
            MutableOpenLimits {
                cache_bytes: mutable_cache.unwrap_or(33 << 20),
                open_shards: mutable_handles.unwrap_or(32),
                ..MutableOpenLimits::default()
            },
        )?)
    } else if use_shards {
        Box::new(ShardedPack::open(
            database,
            ShardOpenLimits {
                cache_bytes: 1 << 20,
                ..ShardOpenLimits::default()
            },
        )?)
    } else if use_positions {
        Box::new(PositionStore::open(
            database,
            OpenLimits {
                cache_bytes: 1 << 20,
                ..OpenLimits::default()
            },
        )?)
    } else if use_pack {
        Box::new(Pack::open(
            database,
            PackOpenLimits {
                cache_bytes: 1 << 20,
                ..PackOpenLimits::default()
            },
        )?)
    } else {
        Box::new(Store::open(
            database,
            OpenLimits {
                cache_bytes: 1 << 20,
                ..OpenLimits::default()
            },
        )?)
    };
    let mut load = LoadLimits::default();
    load.verification.time = Some(budget.saturating_sub(started.elapsed()));
    let reference = ReducedTable::load(reference, load)?;
    let loaded = started.elapsed();
    let initial_seed = seed;
    let mut checked = 0;
    let mut covered = 0;
    let mut missing = 0;
    for ordinal in 0..samples {
        if ordinal % 32 == 0 && started.elapsed() >= budget {
            break;
        }
        seed = seed.wrapping_add(0x9e3779b97f4a7c15);
        let mut random = seed;
        random = (random ^ (random >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        random = (random ^ (random >> 27)).wrapping_mul(0x94d049bb133111eb);
        random ^= random >> 31;
        let drawn = random & size.edge_mask();
        let graph = Graph::from_drawn(size, drawn)?;
        let expected = reference
            .probe(graph)
            .ok_or("reference does not cover audit query")?;
        if let Some(actual) = database.probe(graph)? {
            if actual.value != expected.value {
                return Err(format!("value mismatch at {drawn:x}").into());
            }
            if let Some(action) = actual.best {
                let (child, captures) = graph.play(action)?;
                let value = reference
                    .probe(child)
                    .ok_or("reference does not cover recommended child")?
                    .value;
                let candidate = if captures > 0 {
                    i16::from(captures) + value
                } else {
                    -value
                };
                if candidate != actual.value {
                    return Err(format!("suboptimal store action at {drawn:x}").into());
                }
            } else if graph.coins() != 0 {
                return Err("missing nonterminal store action".into());
            }
            covered += 1;
        } else {
            missing += 1;
        }
        checked += 1;
    }
    println!(
        "{{\"source_kind\":\"{}\",\"size\":{},\"seed\":{initial_seed},\"requested\":{samples},\"checked\":{checked},\"covered\":{covered},\"missing\":{missing},\"value_or_action_mismatches\":0,\"complete_sample\":{},\"complete_coverage_proven\":false,\"setup_seconds\":{},\"query_seconds\":{},\"elapsed_seconds\":{}}}",
        if use_mutable_shards {
            "mutable-position-shards"
        } else if use_shards {
            "graph-shards"
        } else if use_positions {
            "position-store"
        } else if use_pack {
            "graph-pack"
        } else {
            "graph-store"
        },
        size.side(),
        checked == samples,
        loaded.as_secs_f64(),
        started.elapsed().saturating_sub(loaded).as_secs_f64(),
        started.elapsed().as_secs_f64()
    );
    if checked != samples {
        return Err("differential audit time budget exhausted".into());
    }
    Ok(())
}
