//! Bounded calibration from an already verified <=3x3 exact table. No new
//! census or full 5x5 solve. All training/test partitions group full graph keys.
use shark_engine::{
    BoardSize, checksum,
    evaluation::linear::{FEATURE_COUNT, FEATURE_NAMES, FeatureExtractor, Features},
    topology::{Graph, GraphKey, census::ReducedTable, packed::LoadLimits},
};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

struct Row {
    x: Features,
    value: f64,
    group: u64,
}
fn random(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e3779b97f4a7c15);
    let mut v = *state;
    v = (v ^ (v >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    v = (v ^ (v >> 27)).wrapping_mul(0x94d049bb133111eb);
    v ^ (v >> 31)
}
fn fit(rows: &[&Row], lambda: f64) -> [f64; FEATURE_COUNT] {
    let n = FEATURE_COUNT;
    let mut a = vec![vec![0.; n + 1]; n];
    for row in rows {
        for (i, r) in a.iter_mut().enumerate() {
            let x = f64::from(row.x.values[i]);
            for (v, feature) in r[..n].iter_mut().zip(row.x.values) {
                *v += x * f64::from(feature);
            }
            r[n] += x * row.value;
        }
    }
    for (i, r) in a.iter_mut().enumerate() {
        for x in r.iter_mut() {
            *x /= rows.len() as f64;
        }
        if i > 0 {
            r[i] += lambda;
        }
    }
    for i in 0..n {
        let pivot = (i..n)
            .max_by(|&j, &k| a[j][i].abs().total_cmp(&a[k][i].abs()))
            .unwrap();
        a.swap(i, pivot);
        let div = a[i][i];
        assert!(div.abs() > 1e-15);
        for v in &mut a[i][i..=n] {
            *v /= div;
        }
        let pivot = a[i].clone();
        for (k, r) in a.iter_mut().enumerate() {
            if k == i {
                continue;
            }
            let scale = r[i];
            for (v, p) in r[i..=n].iter_mut().zip(&pivot[i..=n]) {
                *v -= scale * p;
            }
        }
    }
    std::array::from_fn(|i| a[i][n])
}
fn metrics(rows: &[&Row], weights: &[f64; FEATURE_COUNT]) -> (f64, f64, f64) {
    let mut squared = 0.;
    let mut absolute = 0.;
    let mut neutral = 0.;
    for r in rows {
        let raw =
            r.x.values
                .iter()
                .zip(weights)
                .map(|(x, w)| f64::from(*x) * w)
                .sum::<f64>();
        let n = f64::from(r.x.coins);
        let v = 2. * ((raw.clamp(-n, n) + n) / 2.).round() - n;
        squared += (raw - r.value).powi(2);
        absolute += (v - r.value).abs();
        neutral += r.value.abs();
    }
    (
        (squared / rows.len() as f64).sqrt(),
        absolute / rows.len() as f64,
        neutral / rows.len() as f64,
    )
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let Some(file) = args.next() else {
        return Err(
            "eval_calibration VERIFIED_TABLE [--samples 100000] [--seed 831818] [--time-ms 30000]"
                .into(),
        );
    };
    let mut samples = 100000u64;
    let mut seed = 831818u64;
    let mut ms = 30000u64;
    while let Some(arg) = args.next() {
        let v = args.next().ok_or("missing calibration option")?;
        match arg.as_str() {
            "--samples" => samples = v.parse()?,
            "--seed" => seed = v.parse()?,
            "--time-ms" => ms = v.parse()?,
            _ => return Err("unknown calibration option".into()),
        }
    }
    if !(1..=500000).contains(&samples) || !(1..=120000).contains(&ms) {
        return Err("calibration caps are 500000 queries and 120000 ms".into());
    }
    let started = Instant::now();
    let budget = Duration::from_millis(ms);
    let original_seed = seed;
    let table = ReducedTable::load(
        &file,
        LoadLimits {
            verification: shark_engine::topology::census::CensusLimits {
                time: Some(budget),
                ..LoadLimits::default().verification
            },
            ..Default::default()
        },
    )?;
    if table.max_coins() > 9 || table.max_edges() > 24 {
        return Err("calibration requires a small table, at most 3x3".into());
    }
    let size = BoardSize::new(3)?;
    let extract = FeatureExtractor::new(size);
    let mut rows = BTreeMap::<GraphKey, Row>::new();
    let mut quiet = 0;
    let mut misses = 0;
    for ordinal in 0..samples {
        if ordinal % 256 == 0 && started.elapsed() >= budget {
            return Err("calibration deadline; no model emitted".into());
        }
        let mut edges: Vec<u8> = (0..size.edge_count()).collect();
        let count = 1 + (random(&mut seed) % u64::from(size.edge_count())) as usize;
        let mut remaining = 0;
        for i in 0..count {
            let j = i + (random(&mut seed) % (edges.len() - i) as u64) as usize;
            edges.swap(i, j);
            remaining |= 1 << edges[i];
        }
        let drawn = size.edge_mask() ^ remaining;
        let f = extract.extract(drawn)?;
        if f.coins == 0 || f.capturable > 0 {
            continue;
        }
        quiet += 1;
        let Some(value) = table.probe(Graph::from_drawn(size, drawn)?) else {
            misses += 1;
            continue;
        };
        assert_eq!(value.prefix_captures, 0);
        if let Some(old) = rows.get(&value.canonical_key) {
            assert_eq!(old.x.values, f.values);
            assert_eq!(old.value, f64::from(value.value));
            continue;
        }
        let mut hash = checksum::update(831818, b"linear-graph-split-v1");
        for word in value.canonical_key.words() {
            hash = checksum::update(hash, &word.to_le_bytes());
        }
        rows.insert(
            value.canonical_key,
            Row {
                x: f,
                value: f64::from(value.value),
                group: hash % 5,
            },
        );
    }
    let train = rows.values().filter(|r| r.group >= 2).collect::<Vec<_>>();
    let validation = rows.values().filter(|r| r.group == 0).collect::<Vec<_>>();
    let test = rows.values().filter(|r| r.group == 1).collect::<Vec<_>>();
    if train.len() < 64 || validation.len() < 64 || test.len() < 64 {
        return Err("too few independent graph groups".into());
    }
    let mut selected = None;
    let mut reports = Vec::new();
    for lambda in [0.00001, 0.0001, 0.001, 0.01, 0.1] {
        if started.elapsed() >= budget {
            return Err("calibration deadline; no model emitted".into());
        }
        let weights = fit(&train, lambda);
        let result = metrics(&validation, &weights);
        reports.push(format!(
            "{{\"lambda\":{lambda},\"validation_rmse\":{},\"validation_mae\":{}}}",
            result.0, result.1
        ));
        if selected
            .as_ref()
            .is_none_or(|(error, _, _)| result.0 < *error)
        {
            selected = Some((result.0, lambda, weights));
        }
    }
    let (_, lambda, weights) = selected.unwrap();
    let (train_rmse, train_mae, _) = metrics(&train, &weights);
    let (validation_rmse, validation_mae, _) = metrics(&validation, &weights);
    let (test_rmse, test_mae, neutral_test_mae) = metrics(&test, &weights);
    let names = FEATURE_NAMES.map(|n| format!("\"{n}\"")).join(",");
    let coefficients = weights.map(|w| format!("{w:.12}")).join(",");
    println!(
        "{{\"schema\":\"linear-evaluation-calibration-v1\",\"board\":3,\"seed\":{original_seed},\"samples\":{samples},\"quiet_queries\":{quiet},\"missing\":{misses},\"unique_graphs\":{},\"train_graphs\":{},\"validation_graphs\":{},\"test_graphs\":{},\"lambda\":{lambda},\"train_rmse\":{train_rmse},\"train_mae\":{train_mae},\"validation_rmse\":{validation_rmse},\"validation_mae\":{validation_mae},\"test_rmse\":{test_rmse},\"test_mae\":{test_mae},\"neutral_test_mae\":{neutral_test_mae},\"features\":[{names}],\"coefficients\":[{coefficients}],\"candidates\":[{}],\"elapsed_seconds\":{}}}",
        rows.len(),
        train.len(),
        validation.len(),
        test.len(),
        reports.join(","),
        started.elapsed().as_secs_f64()
    );
    Ok(())
}
