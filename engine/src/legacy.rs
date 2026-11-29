//! A compatibility boundary for Shark's three remaining-edge vectors.
use crate::{BoardSize, Error, Move, Player, Position};
use std::{fmt, str::FromStr};

const CORE: [&str; 24] = [
    "CD", "ED", "GD", "ID", "CF", "EF", "GF", "IF", "CH", "EH", "GH", "IH", "DC", "DE", "DG", "DI",
    "FC", "FE", "FG", "FI", "HC", "HE", "HG", "HI",
];
const CORNER: [&str; 16] = [
    "AB", "BA", "CB", "BC", "BK", "AJ", "BI", "CJ", "KJ", "JK", "IJ", "JI", "JA", "KB", "JC", "IB",
];
const EDGE: [&str; 20] = [
    "AD", "AF", "AH", "BE", "BG", "DK", "FK", "HK", "EJ", "GJ", "KH", "KF", "KD", "JG", "JE", "HA",
    "FA", "DA", "GB", "EB",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharkPosition {
    core: u32,
    corner: u16,
    edge: u32,
}

impl SharkPosition {
    pub fn new(core: u32, corner: u32, edge: u32) -> Result<Self, Error> {
        if core > 0xff_ffff || corner > 0xffff || edge > 0xf_ffff {
            return Err(Error(
                "Shark vectors must fit 24 core, 16 corner, and 20 side bits".into(),
            ));
        }
        Ok(Self {
            core,
            corner: corner as u16,
            edge,
        })
    }
    pub const fn core(self) -> u32 {
        self.core
    }
    pub const fn corner(self) -> u16 {
        self.corner
    }
    pub const fn edge(self) -> u32 {
        self.edge
    }
    pub const fn packed(self) -> u64 {
        self.core as u64 | ((self.corner as u64) << 24) | ((self.edge as u64) << 40)
    }
    pub fn from_packed(packed: u64) -> Result<Self, Error> {
        if packed >> 60 != 0 {
            return Err(Error("packed Shark position exceeds 60 bits".into()));
        }
        Self::new(
            (packed & 0xff_ffff) as u32,
            ((packed >> 24) & 0xffff) as u32,
            (packed >> 40) as u32,
        )
    }
    pub fn from_position(position: Position) -> Result<Self, Error> {
        if position.size() != BoardSize::FIVE {
            return Err(Error(
                "Shark vector compatibility requires a 5×5 box board".into(),
            ));
        }
        let encode = |names: &[&str]| -> u32 {
            names.iter().enumerate().fold(0, |mask, (bit, name)| {
                let mv: Move = name.parse().expect("legacy move constant");
                mask | if position.is_drawn(mv).expect("5×5 legacy move") {
                    0
                } else {
                    1 << bit
                }
            })
        };
        Self::new(encode(&CORE), encode(&CORNER), encode(&EDGE))
    }
    pub fn to_position(self, scores: [u8; 2], player: Player) -> Result<Position, Error> {
        let mut drawn = 0;
        for (names, remaining) in [
            (&CORE[..], self.core),
            (&CORNER[..], u32::from(self.corner)),
            (&EDGE[..], self.edge),
        ] {
            for (bit, name) in names.iter().enumerate() {
                if remaining & (1 << bit) == 0 {
                    let mv: Move = name.parse()?;
                    drawn |= 1 << mv.index(BoardSize::FIVE)?;
                }
            }
        }
        Position::from_parts(BoardSize::FIVE, drawn, scores, player)
    }
}

impl FromStr for SharkPosition {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self, Error> {
        let parts: Vec<_> = text
            .split([':', ',', ' '])
            .filter(|s| !s.is_empty())
            .collect();
        if parts.len() != 3 {
            return Err(Error(
                "use hexadecimal core:corner:edge, e.g. ffffff:ffff:fffff".into(),
            ));
        }
        let mut values = [0; 3];
        for (value, text) in values.iter_mut().zip(parts) {
            *value = u32::from_str_radix(text.strip_prefix("0x").unwrap_or(text), 16)
                .map_err(|_| Error(format!("invalid hexadecimal Shark vector {text:?}")))?;
        }
        Self::new(values[0], values[1], values[2])
    }
}
impl fmt::Display for SharkPosition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:06x}:{:04x}:{:05x}", self.core, self.corner, self.edge)
    }
}
