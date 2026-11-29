use shark_engine::{
    BoardSize, Position,
    topology::{
        Graph, GraphKey,
        census::{CensusLimits, ReducedSpace, ReducedTable},
        packed::LoadLimits,
    },
};
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

struct Temporary(PathBuf);
impl Temporary {
    fn new() -> Self {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "r818-graphs-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temporary {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn limits() -> CensusLimits {
    CensusLimits {
        time: None,
        ..CensusLimits::default()
    }
}
fn solved(side: u8) -> ReducedTable {
    ReducedSpace::enumerate(
        Graph::from_position(Position::new(BoardSize::new(side).unwrap())),
        limits(),
    )
    .solve()
    .unwrap()
}

#[test]
fn compact_keys_round_trip_small_and_large_graphs_and_reject_invalid_encodings() {
    let size = BoardSize::new(2).unwrap();
    for drawn in 0..=size.edge_mask() {
        let key = Graph::from_drawn(size, drawn)
            .unwrap()
            .canonicalize(256)
            .key;
        assert_eq!(key.compact_len(), key.compact().len());
        assert_eq!(GraphKey::from_compact(&key.compact()).unwrap(), key);
    }
    let mut random = 0x818u64;
    for _ in 0..100 {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        let key = Graph::from_drawn(BoardSize::FIVE, random & BoardSize::FIVE.edge_mask())
            .unwrap()
            .canonicalize(256)
            .key;
        assert_eq!(GraphKey::from_compact(&key.compact()).unwrap(), key);
        assert!(key.compact_len() <= 48);
    }
    let full = Graph::from_position(Position::default())
        .canonicalize(256)
        .key;
    assert_eq!(full.compact_len(), 48);
    assert_eq!(GraphKey::from_compact(&full.compact()).unwrap(), full);
    for bad in [&[][..], &[26], &[1], &[0, 0], &[1, 0], &[1, 5], &[1, 0x81]] {
        assert!(GraphKey::from_compact(bad).is_err(), "accepted {bad:?}");
    }
}

#[test]
fn packed_tables_round_trip_all_values_and_actions_and_publish_atomically() {
    let temporary = Temporary::new();
    let path = temporary.0.join("small.r818gt");
    let table = solved(2);
    table.save(&path).unwrap();
    let original = fs::read(&path).unwrap();
    assert_eq!(original.len() as u64, table.packed_bytes());
    let loaded = ReducedTable::load(&path, LoadLimits::default()).unwrap();
    assert_eq!(loaded.len(), 192);
    assert_eq!(loaded.max_coins(), 4);
    assert_eq!(loaded.max_edges(), 12);
    for drawn in 0..=BoardSize::new(2).unwrap().edge_mask() {
        let graph = Graph::from_drawn(BoardSize::new(2).unwrap(), drawn).unwrap();
        let before = table.probe(graph).unwrap();
        let after = loaded.probe(graph).unwrap();
        assert_eq!(before.value, after.value);
        assert_eq!(before.best, after.best);
    }
    loaded.save(&path).unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(fs::read_dir(&temporary.0).unwrap().count(), 1);
    // A failed publication leaves its target and no temporary output behind.
    let directory = temporary.0.join("directory");
    fs::create_dir(&directory).unwrap();
    assert!(table.save(&directory).is_err());
    assert!(directory.is_dir());
    assert_eq!(fs::read_dir(&temporary.0).unwrap().count(), 2);
}

// Independent bitwise CRC implementation, including mutations whose checksums
// are valid. Bellman verification must reject these instead of trusting a CRC.
fn refresh_checksum(bytes: &mut [u8]) {
    let mut crc = 0u64;
    for &byte in bytes[..40].iter().chain(bytes[64..].iter()) {
        crc ^= u64::from(byte) << 56;
        for _ in 0..8 {
            crc = if crc >> 63 == 0 {
                crc << 1
            } else {
                (crc << 1) ^ 0x42f0e1eba9ea3693
            };
        }
    }
    bytes[40..48].copy_from_slice(&crc.to_le_bytes());
}

#[test]
fn corrupt_truncated_and_semantically_false_files_are_rejected() {
    let temporary = Temporary::new();
    let path = temporary.0.join("small.r818gt");
    solved(1).save(&path).unwrap();
    let original = fs::read(&path).unwrap();
    assert_eq!(original.len(), 88); // Empty graph, then one coin with 1..4 ground links.
    let mut cases = Vec::new();
    for length in [0, 8, 63, 64, original.len() - 1] {
        cases.push(original[..length].to_vec());
    }
    for offset in [0, 8, 14, 48, 65] {
        let mut bad = original.clone();
        bad[offset] ^= 1;
        cases.push(bad);
    }
    let mut trailer = original.clone();
    trailer.push(0);
    cases.push(trailer);
    // First nonempty record is [1, 1, +1, 25, 0] at byte 68.
    assert_eq!(&original[68..73], &[1, 1, 1, 25, 0]);
    let mut false_value = original.clone();
    false_value[70] = (-1i8) as u8;
    refresh_checksum(&mut false_value);
    cases.push(false_value);
    let mut missing = original.clone();
    missing.drain(68..73);
    missing[16..24].copy_from_slice(&4u64.to_le_bytes());
    missing[32..40].copy_from_slice(&19u64.to_le_bytes());
    refresh_checksum(&mut missing);
    cases.push(missing);
    for code in [0u16, 6681, u16::MAX] {
        let mut bad = original.clone();
        bad[71..73].copy_from_slice(&code.to_le_bytes());
        refresh_checksum(&mut bad);
        cases.push(bad);
    }
    let mut duplicate = original.clone();
    duplicate[74] = 1;
    refresh_checksum(&mut duplicate);
    cases.push(duplicate);
    let mut metadata = original.clone();
    metadata[12] = 2;
    refresh_checksum(&mut metadata);
    cases.push(metadata);
    for (index, bytes) in cases.into_iter().enumerate() {
        fs::write(&path, bytes).unwrap();
        assert!(
            ReducedTable::load(&path, LoadLimits::default()).is_err(),
            "accepted corrupt case {index}"
        );
    }
}

#[test]
fn loading_and_solving_honor_work_time_and_cancellation_limits() {
    let temporary = Temporary::new();
    let path = temporary.0.join("small.r818gt");
    let space = ReducedSpace::enumerate(
        Graph::from_position(Position::new(BoardSize::new(2).unwrap())),
        limits(),
    );
    space.solve().unwrap().save(&path).unwrap();
    let mut budget_cases = Vec::new();
    let small = LoadLimits {
        bytes: 64,
        ..LoadLimits::default()
    };
    budget_cases.push(small);
    for verification in [
        CensusLimits {
            states: 1,
            ..limits()
        },
        CensusLimits {
            transitions: 0,
            ..limits()
        },
        CensusLimits {
            canonical_branches: 0,
            ..limits()
        },
        CensusLimits {
            time: Some(Duration::ZERO),
            ..limits()
        },
        CensusLimits {
            cancel: Some(Arc::new(AtomicBool::new(true))),
            ..limits()
        },
    ] {
        if verification.canonical_branches != 0 {
            assert!(space.solve_with_limits(verification.clone()).is_err());
        }
        budget_cases.push(LoadLimits {
            verification,
            ..LoadLimits::default()
        });
    }
    for budget in budget_cases {
        assert!(ReducedTable::load(&path, budget).is_err());
    }
}

#[test]
fn normalized_format_round_trips_and_rejects_false_scores_policies_and_unreduced_keys() {
    use shark_engine::topology::capture::Normalization;
    let temporary = Temporary::new();
    let path = temporary.0.join("normalized.r818gt");
    let table = ReducedSpace::enumerate_with(
        Graph::from_position(Position::new(BoardSize::new(2).unwrap())),
        Normalization::CapturePrefixes,
        limits(),
    )
    .solve()
    .unwrap();
    table.save(&path).unwrap();
    let original = fs::read(&path).unwrap();
    assert_eq!(&original[..8], b"R818GT02");
    assert_eq!(original[14], 1);
    assert_eq!(original.len() as u64, table.packed_bytes());
    let loaded = ReducedTable::load(&path, LoadLimits::default()).unwrap();
    assert_eq!(loaded.normalization(), Normalization::CapturePrefixes);
    assert_eq!(loaded.len(), table.len());
    for drawn in 0..=BoardSize::new(2).unwrap().edge_mask() {
        let graph = Graph::from_drawn(BoardSize::new(2).unwrap(), drawn).unwrap();
        let before = table.probe(graph).unwrap();
        let after = loaded.probe(graph).unwrap();
        assert_eq!(before.value, after.value);
        assert_eq!(before.best, after.best);
    }
    let mut policy = original.clone();
    policy[14] = 2;
    refresh_checksum(&mut policy);
    fs::write(&path, policy).unwrap();
    assert!(ReducedTable::load(&path, LoadLimits::default()).is_err());
    let mut false_value = original.clone();
    let cursor = 68;
    let n = usize::from(false_value[cursor]);
    assert!(n > 0);
    let key_len = 1 + (3 * n + n * (n - 1) / 2).div_ceil(8);
    let v = false_value[cursor + key_len] as i8;
    false_value[cursor + key_len] = if v == 0 { 2 } else { -v } as u8;
    refresh_checksum(&mut false_value);
    fs::write(&path, false_value).unwrap();
    assert!(ReducedTable::load(&path, LoadLimits::default()).is_err());
    let mut missing = original;
    missing.drain(64..68);
    let count = table.len() as u64 - 1;
    let payload = missing.len() as u64 - 64;
    missing[16..24].copy_from_slice(&count.to_le_bytes());
    missing[32..40].copy_from_slice(&payload.to_le_bytes());
    refresh_checksum(&mut missing);
    fs::write(&path, missing).unwrap();
    assert!(ReducedTable::load(&path, LoadLimits::default()).is_err());
    // A valid-checksum raw table cannot be relabeled as a normalized table.
    solved(1).save(&path).unwrap();
    let mut disguised = fs::read(&path).unwrap();
    disguised[..8].copy_from_slice(b"R818GT02");
    disguised[8..12].copy_from_slice(&2u32.to_le_bytes());
    disguised[14] = 1;
    refresh_checksum(&mut disguised);
    fs::write(&path, disguised).unwrap();
    assert!(ReducedTable::load(&path, LoadLimits::default()).is_err());
}
