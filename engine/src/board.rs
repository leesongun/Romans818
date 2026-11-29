use std::{fmt, str::FromStr};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error(pub(crate) String);

impl Error {
    /// Construct a data-source error at an integration boundary.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Error {}

/// Boxes per side. The principal Shark board has side 5.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BoardSize(u8);

impl BoardSize {
    pub const FIVE: Self = Self(5);
    pub fn new(side: u8) -> Result<Self, Error> {
        if (1..=5).contains(&side) {
            Ok(Self(side))
        } else {
            Err(Error("board size must be between 1 and 5 boxes".into()))
        }
    }
    pub const fn side(self) -> u8 {
        self.0
    }
    pub const fn edge_count(self) -> u8 {
        2 * self.0 * (self.0 + 1)
    }
    pub const fn box_count(self) -> u8 {
        self.0 * self.0
    }
    pub const fn edge_mask(self) -> u64 {
        (1u64 << self.edge_count()) - 1
    }
}
impl Default for BoardSize {
    fn default() -> Self {
        Self::FIVE
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Player {
    Zero,
    One,
}

impl Player {
    pub fn new(value: u8) -> Result<Self, Error> {
        match value {
            0 => Ok(Self::Zero),
            1 => Ok(Self::One),
            _ => Err(Error("player must be 0 or 1".into())),
        }
    }
    pub const fn index(self) -> usize {
        self as usize
    }
    pub const fn opponent(self) -> Self {
        match self {
            Self::Zero => Self::One,
            Self::One => Self::Zero,
        }
    }
}

/// An edge on Shark's interleaved coordinate grid. Coordinates make a move
/// independent of the board's internal bit indexing and size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Move(u8);

impl Move {
    pub fn new(row: u8, column: u8) -> Result<Self, Error> {
        if row <= 10 && column <= 10 && (row + column) % 2 == 1 {
            Ok(Self::at(row, column))
        } else {
            Err(Error("a move must identify an edge on the A–K grid".into()))
        }
    }
    pub(crate) const fn at(row: u8, column: u8) -> Self {
        Self(row * 11 + column)
    }
    pub const fn row(self) -> u8 {
        self.0 / 11
    }
    pub const fn column(self) -> u8 {
        self.0 % 11
    }

    pub fn index(self, size: BoardSize) -> Result<u8, Error> {
        let n = size.side();
        let (row, col) = (self.row(), self.column());
        if row > 2 * n || col > 2 * n {
            return Err(Error(format!("move {self} is outside the {n}×{n} board")));
        }
        Ok(if row % 2 == 0 {
            row / 2 * n + col / 2
        } else {
            n * (n + 1) + row / 2 * (n + 1) + col / 2
        })
    }

    pub fn from_index(index: u8, size: BoardSize) -> Result<Self, Error> {
        if index >= size.edge_count() {
            return Err(Error(format!("edge index {index} is outside the board")));
        }
        let n = size.side();
        let horizontal = n * (n + 1);
        Ok(if index < horizontal {
            Self::at(2 * (index / n), 2 * (index % n) + 1)
        } else {
            let offset = index - horizontal;
            Self::at(2 * (offset / (n + 1)) + 1, 2 * (offset % (n + 1)))
        })
    }

    /// Little Golem orientation, row, column notation, e.g. AB -> haa.
    pub fn to_golem(self) -> String {
        format!(
            "{}{}{}",
            if self.row() % 2 == 0 { 'h' } else { 'v' },
            (b'a' + self.row() / 2) as char,
            (b'a' + self.column() / 2) as char
        )
    }
}

impl FromStr for Move {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self, Error> {
        let invalid = || {
            Error(format!(
                "invalid move {text:?}; use Shark AB or Little Golem haa notation"
            ))
        };
        match text.as_bytes() {
            [row, col] if row.is_ascii_alphabetic() && col.is_ascii_alphabetic() => Self::new(
                row.to_ascii_uppercase() - b'A',
                col.to_ascii_uppercase() - b'A',
            )
            .map_err(|_| invalid()),
            [orientation, row, col] if row.is_ascii_alphabetic() && col.is_ascii_alphabetic() => {
                let r = row.to_ascii_lowercase() - b'a';
                let c = col.to_ascii_lowercase() - b'a';
                if r > 5 || c > 5 {
                    return Err(invalid());
                }
                match orientation.to_ascii_lowercase() {
                    b'h' => Self::new(2 * r, 2 * c + 1),
                    b'v' => Self::new(2 * r + 1, 2 * c),
                    _ => return Err(invalid()),
                }
                .map_err(|_| invalid())
            }
            _ => Err(invalid()),
        }
    }
}

impl fmt::Display for Move {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}{}",
            (b'A' + self.row()) as char,
            (b'A' + self.column()) as char
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MoveOutcome {
    pub mv: Move,
    pub player: Player,
    /// Row-major bitmask of newly claimed boxes.
    pub captured_boxes: u32,
}
impl MoveOutcome {
    pub const fn captures(self) -> u8 {
        self.captured_boxes.count_ones() as u8
    }
}

/// A validated, copyable state. A set edge bit means drawn. Horizontal edges
/// use row-major order, followed by vertical edges in row-major order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    size: BoardSize,
    drawn: u64,
    scores: [u8; 2],
    player: Player,
}

impl Position {
    pub const fn new(size: BoardSize) -> Self {
        Self {
            size,
            drawn: 0,
            scores: [0; 2],
            player: Player::Zero,
        }
    }
    pub fn from_parts(
        size: BoardSize,
        drawn: u64,
        scores: [u8; 2],
        player: Player,
    ) -> Result<Self, Error> {
        if drawn & !size.edge_mask() != 0 {
            return Err(Error("position contains edges outside the board".into()));
        }
        let result = Self {
            size,
            drawn,
            scores,
            player,
        };
        if u16::from(scores[0]) + u16::from(scores[1]) != u16::from(result.completed_boxes()) {
            return Err(Error(
                "scores must add up to the number of completed boxes".into(),
            ));
        }
        Ok(result)
    }
    pub const fn size(self) -> BoardSize {
        self.size
    }
    pub const fn drawn(self) -> u64 {
        self.drawn
    }
    pub const fn scores(self) -> [u8; 2] {
        self.scores
    }
    pub const fn player(self) -> Player {
        self.player
    }
    pub const fn remaining_edges(self) -> u8 {
        self.size.edge_count() - self.drawn.count_ones() as u8
    }
    pub const fn is_over(self) -> bool {
        self.drawn == self.size.edge_mask()
    }
    pub fn margin(self) -> i16 {
        i16::from(self.scores[0]) - i16::from(self.scores[1])
    }

    pub fn completed_box_mask(self) -> u32 {
        let mut mask = 0;
        for row in 0..self.size.side() {
            for col in 0..self.size.side() {
                let edges = box_mask(self.size, row, col);
                if self.drawn & edges == edges {
                    mask |= 1 << (row * self.size.side() + col);
                }
            }
        }
        mask
    }
    pub fn completed_boxes(self) -> u8 {
        self.completed_box_mask().count_ones() as u8
    }
    pub fn legal_moves(self) -> Moves {
        Moves {
            size: self.size,
            bits: self.size.edge_mask() & !self.drawn,
        }
    }
    pub fn is_drawn(self, mv: Move) -> Result<bool, Error> {
        Ok(self.drawn & (1 << mv.index(self.size)?) != 0)
    }

    pub fn preview(self, mv: Move) -> Result<MoveOutcome, Error> {
        let index = mv.index(self.size)?;
        if self.drawn & (1 << index) != 0 {
            return Err(Error(format!("edge {mv} is already drawn")));
        }
        let next = self.drawn | (1 << index);
        let mut captured = 0;
        let mut adjacent = adjacent_boxes(self.size, mv);
        while adjacent != 0 {
            let b = adjacent.trailing_zeros() as u8;
            adjacent &= adjacent - 1;
            let mask = box_mask(self.size, b / self.size.side(), b % self.size.side());
            if next & mask == mask {
                captured |= 1 << b;
            }
        }
        Ok(MoveOutcome {
            mv,
            player: self.player,
            captured_boxes: captured,
        })
    }

    /// Invalid moves leave the position unchanged.
    pub fn play(&mut self, mv: Move) -> Result<MoveOutcome, Error> {
        let outcome = self.preview(mv)?;
        self.drawn |= 1 << mv.index(self.size)?;
        self.scores[self.player.index()] += outcome.captures();
        if outcome.captures() == 0 {
            self.player = self.player.opponent();
        }
        Ok(outcome)
    }
}
impl Default for Position {
    fn default() -> Self {
        Self::new(BoardSize::default())
    }
}

pub struct Moves {
    size: BoardSize,
    bits: u64,
}
impl Iterator for Moves {
    type Item = Move;
    fn next(&mut self) -> Option<Move> {
        if self.bits == 0 {
            return None;
        }
        let index = self.bits.trailing_zeros() as u8;
        self.bits &= self.bits - 1;
        Some(Move::from_index(index, self.size).expect("masked edge index"))
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        let count = self.bits.count_ones() as usize;
        (count, Some(count))
    }
}
impl ExactSizeIterator for Moves {}

impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let n = self.size.side();
        write!(f, "    ")?;
        for col in 0..=n {
            write!(f, "{:<4}", (b'A' + 2 * col) as char)?;
        }
        writeln!(f)?;
        for row in 0..=n {
            write!(f, "{}   ", (b'A' + 2 * row) as char)?;
            for col in 0..n {
                let drawn = self.drawn & (1 << (row * n + col)) != 0;
                write!(f, "+{}", if drawn { "---" } else { "   " })?;
            }
            writeln!(f, "+")?;
            if row < n {
                write!(f, "{}   ", (b'B' + 2 * row) as char)?;
                for col in 0..=n {
                    let index = n * (n + 1) + row * (n + 1) + col;
                    write!(
                        f,
                        "{}",
                        if self.drawn & (1 << index) != 0 {
                            '|'
                        } else {
                            ' '
                        }
                    )?;
                    if col < n {
                        let mask = box_mask(self.size, row, col);
                        write!(f, " {} ", if self.drawn & mask == mask { '#' } else { ' ' })?;
                    }
                }
                writeln!(f)?;
            }
        }
        write!(
            f,
            "{}–{}; player {} to move; {} edges left",
            self.scores[0],
            self.scores[1],
            self.player as u8,
            self.remaining_edges()
        )
    }
}

pub(crate) fn box_mask(size: BoardSize, row: u8, col: u8) -> u64 {
    let n = size.side();
    let left = n * (n + 1) + row * (n + 1) + col;
    (1 << (row * n + col)) | (1 << ((row + 1) * n + col)) | (1 << left) | (1 << (left + 1))
}

pub(crate) fn adjacent_boxes(size: BoardSize, mv: Move) -> u32 {
    let n = size.side();
    let (row, col) = (mv.row() / 2, mv.column() / 2);
    let mut boxes = 0;
    if mv.row() % 2 == 0 {
        if row > 0 {
            boxes |= 1 << ((row - 1) * n + col);
        }
        if row < n {
            boxes |= 1 << (row * n + col);
        }
    } else {
        if col > 0 {
            boxes |= 1 << (row * n + col - 1);
        }
        if col < n {
            boxes |= 1 << (row * n + col);
        }
    }
    boxes
}
