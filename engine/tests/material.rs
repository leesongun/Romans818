use shark_engine::{
    BoardSize, Move, Player, Position, SearchLimits, Searcher, StopReason, evaluation::Evaluation,
};
use std::{
    collections::HashMap,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

fn position(size: BoardSize, drawn: u64, player: Player) -> Position {
    let mut p = Position::new(size);
    for m in p.legal_moves().collect::<Vec<_>>() {
        if drawn & (1 << m.index(size).unwrap()) != 0 {
            p.play(m).unwrap();
        }
    }
    Position::from_parts(size, drawn, [p.completed_boxes(), 0], player).unwrap()
}
type Memo = HashMap<(u64, u8, Player), i16>;
// Independent absolute-score minimax, without windows, pruning or estimates.
fn minimax(p: Position, memo: &mut Memo) -> i16 {
    if p.is_over() {
        return p.margin();
    }
    let key = (p.drawn(), p.scores()[0], p.player());
    if let Some(&v) = memo.get(&key) {
        return v;
    }
    let values = p.legal_moves().map(|m| {
        let mut c = p;
        c.play(m).unwrap();
        minimax(c, memo)
    });
    let v = if p.player() == Player::Zero {
        values.max().unwrap()
    } else {
        values.min().unwrap()
    };
    memo.insert(key, v);
    v
}
fn limits(depth: u8) -> SearchLimits {
    SearchLimits {
        time: None,
        nodes: None,
        depth,
        cancel: None,
    }
}
fn plain(size: BoardSize, bytes: usize) -> Searcher {
    Searcher::new(size, bytes)
        .unwrap()
        .with_capture_oracle(false)
        .with_capture_prefixes(false)
        .with_component_oracle(false)
}
fn check(p: Position, s: &mut Searcher, memo: &mut Memo) -> u64 {
    let r = s.analyze(p, limits(60)).unwrap();
    let expected = minimax(p, memo);
    assert!(r.exact && r.material_bounds);
    assert_eq!(r.projected_margin(p), expected, "{:x}", p.drawn());
    if let Some(m) = r.best_move {
        let mut c = p;
        c.play(m).unwrap();
        assert_eq!(minimax(c, memo), expected, "winning witness {m}");
    } else {
        assert!(p.is_over());
    }
    assert!(r.material_cache_hits <= r.material_cutoffs);
    r.material_cutoffs
}

#[test]
fn every_small_mask_and_mover_keeps_its_value_and_a_winning_witness() {
    let size = BoardSize::new(2).unwrap();
    let mut memo = Memo::new();
    for (bytes, topology, pvs, oracles) in [
        (0, 0, false, false),
        (8192, 0, true, false),
        (8192, 12, true, false),
        (8192, 12, true, true),
    ] {
        let mut s = plain(size, bytes)
            .with_topology_limit(topology)
            .unwrap()
            .with_principal_variation_search(pvs)
            .with_capture_oracle(oracles)
            .with_capture_prefixes(oracles)
            .with_component_oracle(oracles);
        let mut cutoffs = 0;
        for drawn in 0..=size.edge_mask() {
            for player in [Player::Zero, Player::One] {
                cutoffs += check(position(size, drawn, player), &mut s, &mut memo);
            }
        }
        assert!(
            cutoffs > 0,
            "exercise material cutoffs in each configuration"
        );
    }
}

fn ladder_edges() -> [u8; 7] {
    [(1, 2), (1, 4), (3, 2), (3, 4), (2, 1), (2, 3), (2, 5)]
        .map(|(r, c)| Move::new(r, c).unwrap().index(BoardSize::FIVE).unwrap())
}

#[test]
fn five_board_ladder_subsets_cover_extra_turns_and_control_with_both_oracle_settings() {
    let size = BoardSize::FIVE;
    let mut memo = Memo::new();
    for (bytes, pvs, oracles) in [(0, false, false), (8192, true, false), (8192, true, true)] {
        let mut s = plain(size, bytes)
            .with_topology_limit(if bytes == 0 { 0 } else { 60 })
            .unwrap()
            .with_principal_variation_search(pvs)
            .with_capture_oracle(oracles)
            .with_capture_prefixes(oracles)
            .with_component_oracle(oracles);
        for mask in 0..128u64 {
            let remaining = ladder_edges()
                .into_iter()
                .enumerate()
                .fold(0, |r, (i, e)| r | (((mask >> i) & 1) << e));
            for player in [Player::Zero, Player::One] {
                check(
                    position(size, size.edge_mask() ^ remaining, player),
                    &mut s,
                    &mut memo,
                );
            }
        }
    }
}

#[test]
fn a_proved_all_box_move_certifies_a_shallow_root_despite_other_estimated_children() {
    let size = BoardSize::FIVE;
    let remaining = ladder_edges().into_iter().fold(0, |r, e| r | (1 << e));
    let p = position(size, size.edge_mask() ^ remaining, Player::One);
    let mut memo = Memo::new();
    for pvs in [false, true] {
        let mut on = plain(size, 8192).with_principal_variation_search(pvs);
        let mut off = plain(size, 8192)
            .with_principal_variation_search(pvs)
            .with_material_bounds(false);
        let a = on.analyze(p, limits(1)).unwrap();
        let b = off.analyze(p, limits(1)).unwrap();
        assert!(a.exact && a.value == 6 && a.material_cutoffs > 0);
        assert!(!b.exact && !b.material_bounds && b.material_cutoffs == 0);
        assert_eq!(a.projected_margin(p), minimax(p, &mut memo));
        let mut c = p;
        c.play(a.best_move.unwrap()).unwrap();
        assert_eq!(minimax(c, &mut memo), minimax(p, &mut memo));
        assert!(a.nodes < b.nodes);
        let warm = on.analyze(p, limits(1)).unwrap();
        assert!(warm.exact && warm.value == 6 && warm.table_hits > 0);
        assert_eq!(
            warm.material_cutoffs, 0,
            "already exact cache rows need no promotion"
        );
    }
}

#[test]
fn heuristic_maxima_and_interrupted_searches_never_create_proofs() {
    let size = BoardSize::new(2).unwrap();
    let mut memo = Memo::new();
    let mut estimated_maxima = 0;
    for evaluation in [
        Evaluation::Neutral,
        Evaluation::Tactical,
        Evaluation::Playout,
        Evaluation::Linear,
    ] {
        let mut s = plain(size, 0).with_evaluation(evaluation);
        for drawn in (0..=size.edge_mask()).step_by(13) {
            let p = position(size, drawn, Player::One);
            let r = s.analyze(p, limits(0)).unwrap();
            if r.heuristic_leaves > 0 {
                assert!(!r.exact && r.material_cutoffs == 0);
                estimated_maxima +=
                    u64::from(r.value == i16::from(size.box_count() - p.completed_boxes()));
            } else {
                assert!(r.exact);
                assert_eq!(r.projected_margin(p), minimax(p, &mut memo));
            }
        }
    }
    assert!(
        estimated_maxima > 0,
        "exercise a heuristic at the physical maximum"
    );
    for (limit, reason) in [
        (
            SearchLimits {
                nodes: Some(0),
                ..limits(60)
            },
            StopReason::NodeLimit,
        ),
        (
            SearchLimits {
                time: Some(Duration::ZERO),
                ..limits(60)
            },
            StopReason::TimeLimit,
        ),
        (
            SearchLimits {
                cancel: Some(Arc::new(AtomicBool::new(true))),
                ..limits(60)
            },
            StopReason::Cancelled,
        ),
    ] {
        let mut s = plain(size, 8192);
        check(Position::new(size), &mut s, &mut memo);
        let r = s.analyze(Position::new(size), limit).unwrap();
        assert!(!r.exact && r.stopped == reason);
        assert_eq!((r.material_cutoffs, r.material_cache_hits), (0, 0));
    }
}
