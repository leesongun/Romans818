//! Bounded lookup audit and exact subgame repair. Full sweeps are limited to
//! boards at most 3x3; 5x5 can only sample under explicit work/time budgets.
use shark_engine::{
    BoardSize,
    topology::{
        Graph,
        census::{CensusLimits, ReducedSpace, ReducedTable},
        packed::LoadLimits,
    },
};
use std::{
    env,
    error::Error,
    path::PathBuf,
    time::{Duration, Instant},
};

const HELP: &str =
    "coverage FILE [--size 3] [--samples 10000] [--seed 818] [--time-ms 10000] [--exhaustive]
  --repair OUTPUT              Add complete proofs for missing queries, then verify and save
  --repair-states N            Cumulative newly evaluated states (default 100000)
  --repair-transitions N       Cumulative enumeration/solve work (default 1000000)
Random queries are capped at 100000. Full sweeps require size <= 3. The whole job,
including load and final verification, has at most 120000 ms. Failed or incomplete
repair never replaces the output file. Random coverage never certifies all states.";

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let Some(file) = args.next() else {
        println!("{HELP}");
        return Ok(());
    };
    if file == "--help" {
        println!("{HELP}");
        return Ok(());
    }
    let mut size = BoardSize::new(3)?;
    let mut samples = 10_000u64;
    let mut seed = 818u64;
    let mut time_ms = 10_000;
    let mut exhaustive = false;
    let mut output = None::<PathBuf>;
    let mut repair_state_budget = 100_000usize;
    let mut repair_transition_budget = 1_000_000u64;
    while let Some(arg) = args.next() {
        if arg == "--exhaustive" {
            exhaustive = true;
            continue;
        }
        let value = args.next().ok_or("missing coverage option value")?;
        match arg.as_str() {
            "--size" => size = BoardSize::new(value.parse()?)?,
            "--samples" => samples = value.parse()?,
            "--seed" => seed = value.parse()?,
            "--time-ms" => time_ms = value.parse()?,
            "--repair" => output = Some(value.into()),
            "--repair-states" => repair_state_budget = value.parse()?,
            "--repair-transitions" => repair_transition_budget = value.parse()?,
            _ => return Err(format!("unknown coverage option {arg}").into()),
        }
    }
    if samples > 100_000 {
        return Err("random coverage is capped at 100000 samples".into());
    }
    if exhaustive && size.side() > 3 {
        return Err("full coverage sweeps are restricted to boards no larger than 3x3".into());
    }
    if time_ms > 120_000 {
        return Err("coverage time is capped at 120000 ms".into());
    }
    if repair_state_budget > 1_000_000 || repair_transition_budget > 10_000_000 {
        return Err("repair is capped at 1000000 states and 10000000 transitions".into());
    }
    let budget = Duration::from_millis(time_ms);
    let started = Instant::now();
    let mut load = LoadLimits::default();
    load.verification.time = Some(budget);
    let verification = load.verification.clone();
    let mut table = ReducedTable::load(file, load)?;
    let loaded = started.elapsed();
    let original_states = table.len();
    let original_seed = seed;
    let requested = if exhaustive {
        1u64 << size.edge_count()
    } else {
        samples
    };
    let mut checked = 0;
    let mut found = 0;
    let mut missing = 0;
    let mut labeling = 0;
    let mut initial_misses = 0;
    let mut first_missing = Vec::new();
    let mut repaired_roots = 0;
    let mut repair_states = 0usize;
    let mut repair_transitions = 0u64;
    let mut repair_time = Duration::ZERO;
    for ordinal in 0..requested {
        if ordinal % 256 == 0 && started.elapsed() >= budget {
            break;
        }
        let drawn = if exhaustive {
            ordinal
        } else {
            random(&mut seed) & size.edge_mask()
        };
        let graph = Graph::from_drawn(size, drawn)?;
        let mut probe = table.probe(graph);
        if probe.is_none() {
            initial_misses += 1;
            if first_missing.len() < 8 {
                first_missing.push(format!("\"{drawn:015x}\""));
            }
            let normalized = table.normalization().apply(graph, table.labeling_limit());
            if !normalized.complete {
                labeling += 1;
            } else if output.is_some() {
                let before = Instant::now();
                let mut limits = CensusLimits {
                    states: repair_state_budget.saturating_sub(repair_states),
                    transitions: repair_transition_budget.saturating_sub(repair_transitions),
                    canonical_branches: table.labeling_limit(),
                    time: Some(budget.saturating_sub(started.elapsed())),
                    cancel: None,
                };
                let space =
                    ReducedSpace::enumerate_with(graph, table.normalization(), limits.clone());
                if !space.complete() {
                    return Err(format!(
                        "coverage repair stopped: {}; no output written",
                        space.stopped()
                    )
                    .into());
                }
                repair_states += space.states().len();
                repair_transitions += space.attempted_transitions();
                limits.states = space.states().len();
                limits.transitions = repair_transition_budget.saturating_sub(repair_transitions);
                limits.time = Some(budget.saturating_sub(started.elapsed()));
                let extra = space.solve_with_limits(limits)?;
                repair_transitions += space.stored_transitions() as u64;
                let mut merge_limits = verification.clone();
                merge_limits.time = Some(budget.saturating_sub(started.elapsed()));
                table = table.merge(&extra, merge_limits)?;
                repaired_roots += 1;
                repair_time += before.elapsed();
                probe = table.probe(graph);
            }
        }
        if let Some(probe) = probe {
            if let Some(action) = probe.best {
                graph.play(action)?;
            } else if graph.coins() != 0 {
                return Err("covered graph has no legal action".into());
            }
            found += 1;
        } else {
            missing += 1;
        }
        checked += 1;
        if exhaustive && checked % 1_000_000 == 0 {
            eprintln!(
                "coverage: {checked}/{requested}; repaired roots {repaired_roots}; stored cores {}",
                table.len()
            );
        }
    }
    let mut saved = false;
    if let Some(path) = &output {
        if checked == requested && missing == 0 && labeling == 0 {
            let mut limits = verification.clone();
            limits.time = Some(budget.saturating_sub(started.elapsed()));
            table.verify(limits)?;
            table.save(path)?;
            saved = true;
        }
    }
    let root = table
        .probe(Graph::from_drawn(size, 0)?)
        .map(|p| p.value.to_string())
        .unwrap_or_else(|| "null".into());
    let complete = exhaustive && checked == requested && missing == 0 && labeling == 0;
    println!(
        "{{\"backend\":\"{}\",\"size\":{},\"seed\":{original_seed},\"exhaustive\":{exhaustive},\"requested\":{requested},\"checked\":{checked},\"found\":{found},\"missing\":{missing},\"initial_misses\":{initial_misses},\"canonical_budget_misses\":{labeling},\"complete_coverage_proven\":{complete},\"table_states\":{},\"added_states\":{},\"packed_bytes\":{},\"repaired_roots\":{repaired_roots},\"repair_states_evaluated\":{repair_states},\"repair_transitions\":{repair_transitions},\"saved\":{saved},\"load_seconds\":{},\"audit_seconds\":{},\"repair_seconds\":{},\"root_future_margin\":{root},\"first_missing_drawn\":[{}]}}",
        table.normalization().backend(),
        size.side(),
        table.len(),
        table.len() - original_states,
        table.packed_bytes(),
        loaded.as_secs_f64(),
        started.elapsed().saturating_sub(loaded).as_secs_f64(),
        repair_time.as_secs_f64(),
        first_missing.join(",")
    );
    if (exhaustive && !complete) || (output.is_some() && !saved) {
        return Err("coverage/repair incomplete; no output written".into());
    }
    Ok(())
}
fn random(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e3779b97f4a7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
    z ^ (z >> 31)
}
