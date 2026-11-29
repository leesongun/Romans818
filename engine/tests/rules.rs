use shark_engine::{BoardSize, Game, Move, Player, Position, SharkPosition};

#[test]
fn original_shark_traces_match_every_state_and_restore_history() {
    let mut game = Game::default();
    let mut snapshots = Vec::new();
    let mut checked = 0;
    for line in include_str!("fixtures/shark-traces.tsv")
        .lines()
        .filter(|l| !l.starts_with('#'))
    {
        let fields: Vec<_> = line.split_whitespace().collect();
        let number = |i: usize| fields[i].parse::<usize>().unwrap();
        let ply = number(1);
        if ply == 0 {
            if !snapshots.is_empty() {
                restore(&mut game, &snapshots);
            }
            game = Game::default();
            snapshots.clear();
        } else {
            let before = game.position();
            let mv = fields[2].parse().unwrap();
            let preview = before.preview(mv).unwrap();
            assert_eq!(before, game.position());
            assert_eq!(usize::from(preview.captures()), number(3));
            assert_eq!(game.play(mv).unwrap(), preview);
        }
        let p = game.position();
        let encoded = SharkPosition::from_position(p).unwrap();
        assert_eq!(encoded.core(), u32::from_str_radix(fields[4], 16).unwrap());
        assert_eq!(
            encoded.corner(),
            u16::from_str_radix(fields[5], 16).unwrap()
        );
        assert_eq!(encoded.edge(), u32::from_str_radix(fields[6], 16).unwrap());
        assert_eq!(p.scores(), [number(7) as u8, number(8) as u8]);
        assert_eq!(p.player().index(), number(9));
        assert_eq!(game.turns(), number(10));
        assert_eq!(usize::from(p.completed_boxes()), number(11));
        assert_eq!(encoded.to_position(p.scores(), p.player()).unwrap(), p);
        assert_eq!(
            SharkPosition::from_packed(encoded.packed()).unwrap(),
            encoded
        );
        snapshots.push(p);
        checked += 1;
    }
    restore(&mut game, &snapshots);
    assert_eq!(checked, 16 * 61);
}

fn restore(game: &mut Game, positions: &[Position]) {
    for p in positions[..positions.len() - 1].iter().rev() {
        game.undo().unwrap();
        assert_eq!(game.position(), *p);
    }
    assert!(game.undo().is_none());
    for p in &positions[1..] {
        game.redo().unwrap();
        assert_eq!(game.position(), *p);
    }
    assert!(game.redo().is_none());
}

#[test]
fn all_original_notations_and_native_indices_round_trip() {
    for line in include_str!("fixtures/shark-notations.tsv")
        .lines()
        .filter(|l| !l.starts_with('#'))
    {
        let (shark, golem) = line.split_once('\t').unwrap();
        let mv: Move = shark.parse().unwrap();
        assert_eq!(mv.to_golem(), golem);
        assert_eq!(golem.parse::<Move>().unwrap(), mv);
        assert_eq!(golem.to_uppercase().parse::<Move>().unwrap(), mv);
        assert_eq!(shark.to_lowercase().parse::<Move>().unwrap(), mv);
    }
    for side in 1..=5 {
        let size = BoardSize::new(side).unwrap();
        for index in 0..size.edge_count() {
            let mv = Move::from_index(index, size).unwrap();
            assert_eq!(mv.index(size).unwrap(), index);
        }
        assert!(Move::from_index(size.edge_count(), size).is_err());
    }
}

#[test]
fn invalid_inputs_do_not_change_state_or_redo_history() {
    for bad in [
        "", "A", "AAAA", "AA", "BB", "ZZ", "A@", "hff", "vff", "éA", "vaaX",
    ] {
        assert!(bad.parse::<Move>().is_err(), "{bad}");
    }
    let mut game = Game::default();
    game.play("AB".parse().unwrap()).unwrap();
    game.play("BA".parse().unwrap()).unwrap();
    game.undo().unwrap();
    let before = game.to_record();
    assert!(game.play("AB".parse().unwrap()).is_err());
    assert_eq!(game.to_record(), before);
    assert!(game.redo().is_some());
    game.undo().unwrap();
    game.play("CB".parse().unwrap()).unwrap();
    assert!(game.redo().is_none());

    assert!(BoardSize::new(0).is_err());
    assert!(BoardSize::new(6).is_err());
    assert!(Player::new(2).is_err());
    assert!(Position::from_parts(BoardSize::FIVE, 1 << 60, [0, 0], Player::Zero).is_err());
    assert!(Position::from_parts(BoardSize::FIVE, 0, [255, 255], Player::Zero).is_err());
    assert!(SharkPosition::new(1 << 24, 0, 0).is_err());
    assert!(SharkPosition::new(0, 1 << 16, 0).is_err());
    assert!(SharkPosition::new(0, 0, 1 << 20).is_err());
    assert!(SharkPosition::from_packed(1 << 60).is_err());
    let small = Position::new(BoardSize::new(2).unwrap());
    assert!(SharkPosition::from_position(small).is_err());
    assert!(small.preview("KJ".parse().unwrap()).is_err());
}

#[test]
fn records_preserve_imported_positions_and_redo_and_reject_corruption() {
    let mut original = Game::default();
    for text in ["AB", "BA", "CB", "BC", "AD", "AF"] {
        original.play(text.parse().unwrap()).unwrap();
    }
    original.undo();
    original.undo();
    let saved = original.to_record();
    let mut loaded = Game::from_record(&saved).unwrap();
    assert_eq!(loaded.to_record(), saved);
    while original.redo().is_some() {
        loaded.redo().unwrap();
        assert_eq!(original.position(), loaded.position());
    }
    let mut imported = Game::from_position(original.position());
    imported.play("AH".parse().unwrap()).unwrap();
    assert_eq!(
        Game::from_record(&imported.to_record())
            .unwrap()
            .to_record(),
        imported.to_record()
    );
    for bad in [
        saved.replace("romans818 1", "romans818 2"),
        saved.replace("size 5", "size 6"),
        saved.replace("redo AD AF", "redo AD AD"),
        saved.replace("moves AB BA CB BC", "moves AB AB"),
        format!("{saved}unexpected\n"),
        "romans818 1\n".into(),
    ] {
        assert!(Game::from_record(&bad).is_err(), "accepted {bad:?}");
    }
}

#[test]
fn all_supported_sizes_finish_with_consistent_scores_and_extra_turns() {
    for side in 1..=5 {
        let mut p = Position::new(BoardSize::new(side).unwrap());
        let moves: Vec<_> = p.legal_moves().collect();
        for mv in moves {
            let player = p.player();
            let result = p.play(mv).unwrap();
            assert_eq!(
                p.player(),
                if result.captures() == 0 {
                    player.opponent()
                } else {
                    player
                }
            );
            assert_eq!(p.completed_boxes(), p.scores().iter().sum());
        }
        assert!(p.is_over());
        assert_eq!(p.scores().iter().sum::<u8>(), side * side);
        assert_eq!(p.legal_moves().len(), 0);
    }
}
