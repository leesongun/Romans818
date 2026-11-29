use crate::{BoardSize, Error, Move, MoveOutcome, Player, Position};

#[derive(Clone, Debug)]
struct Step {
    before: Position,
    outcome: MoveOutcome,
}

/// History and redo state are separate from the compact search position.
#[derive(Clone, Debug)]
pub struct Game {
    initial: Position,
    position: Position,
    history: Vec<Step>,
    redo: Vec<Move>,
}

impl Game {
    pub fn new(size: BoardSize) -> Self {
        Self::from_position(Position::new(size))
    }
    pub fn from_position(position: Position) -> Self {
        Self {
            initial: position,
            position,
            history: Vec::new(),
            redo: Vec::new(),
        }
    }
    pub fn position(&self) -> Position {
        self.position
    }
    pub fn history(&self) -> impl ExactSizeIterator<Item = Move> + '_ {
        self.history.iter().map(|s| s.outcome.mv)
    }
    pub fn redo_moves(&self) -> impl ExactSizeIterator<Item = Move> + '_ {
        self.redo.iter().rev().copied()
    }
    /// Noncapturing turns in the recorded history. Matches Shark's counter for
    /// games that begin with an empty board.
    pub fn turns(&self) -> usize {
        self.history
            .iter()
            .filter(|s| s.outcome.captures() == 0)
            .count()
    }
    pub fn play(&mut self, mv: Move) -> Result<MoveOutcome, Error> {
        let before = self.position;
        let outcome = self.position.play(mv)?;
        self.history.push(Step { before, outcome });
        self.redo.clear();
        Ok(outcome)
    }
    pub fn undo(&mut self) -> Option<MoveOutcome> {
        let step = self.history.pop()?;
        self.position = step.before;
        self.redo.push(step.outcome.mv);
        Some(step.outcome)
    }
    pub fn redo(&mut self) -> Option<MoveOutcome> {
        let mv = *self.redo.last()?;
        let before = self.position;
        let outcome = self.position.play(mv).expect("validated redo history");
        self.redo.pop();
        self.history.push(Step { before, outcome });
        Some(outcome)
    }
    /// Versioned text format, including imported initial positions and redo.
    pub fn to_record(&self) -> String {
        let initial = self.initial;
        let history = self
            .history()
            .map(|mv| mv.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        let redo = self
            .redo_moves()
            .map(|mv| mv.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        format!(
            "romans818 1\nsize {}\nposition {:015x} {} {} {}\nmoves {}\nredo {}\n",
            initial.size().side(),
            initial.drawn(),
            initial.scores()[0],
            initial.scores()[1],
            initial.player() as u8,
            history,
            redo
        )
    }
    pub fn from_record(text: &str) -> Result<Self, Error> {
        let mut lines = text.lines();
        if lines.next() != Some("romans818 1") {
            return Err(Error("unsupported record; expected romans818 1".into()));
        }
        let field = |line: Option<&str>, name: &str| -> Result<String, Error> {
            let line = line.ok_or_else(|| Error(format!("missing record field {name}")))?;
            if line == name {
                return Ok(String::new());
            }
            line.strip_prefix(&format!("{name} "))
                .map(str::to_owned)
                .ok_or_else(|| Error(format!("expected record field {name}")))
        };
        let side = field(lines.next(), "size")?
            .parse()
            .map_err(|_| Error("invalid record size".into()))?;
        let size = BoardSize::new(side)?;
        let raw = field(lines.next(), "position")?;
        let parts: Vec<_> = raw.split_whitespace().collect();
        if parts.len() != 4 {
            return Err(Error(
                "position requires edges, two scores, and player".into(),
            ));
        }
        let drawn = u64::from_str_radix(parts[0], 16)
            .map_err(|_| Error("invalid record edge mask".into()))?;
        let number = |s: &str| {
            s.parse::<u8>()
                .map_err(|_| Error(format!("invalid record number {s:?}")))
        };
        let initial = Position::from_parts(
            size,
            drawn,
            [number(parts[1])?, number(parts[2])?],
            Player::new(number(parts[3])?)?,
        )?;
        let history = field(lines.next(), "moves")?;
        let redo = field(lines.next(), "redo")?;
        if lines.any(|line| !line.trim().is_empty()) {
            return Err(Error("unexpected record data".into()));
        }
        let mut game = Self::from_position(initial);
        for mv in history.split_whitespace() {
            game.play(mv.parse()?)?;
        }
        let mut preview = game.position;
        let mut pending = Vec::new();
        for mv in redo.split_whitespace() {
            let mv = mv.parse()?;
            preview.play(mv)?;
            pending.push(mv);
        }
        pending.reverse();
        game.redo = pending;
        Ok(game)
    }
}
impl Default for Game {
    fn default() -> Self {
        Self::new(BoardSize::default())
    }
}
