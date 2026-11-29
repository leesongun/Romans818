//! Native Dots and Boxes rules, exact endgames, and bounded search.
//!
//! Search values are future box margins for the player to move. Already claimed
//! boxes and player identities are deliberately absent from transposition keys.

pub mod board;
mod chains;
pub mod checksum;
pub mod endgame;
pub mod evaluation;
pub mod game;
mod geometry;
pub mod legacy;
pub mod montecarlo;
pub mod search;
pub mod tablebase;
pub mod topology;

pub use board::{BoardSize, Error, Move, MoveOutcome, Player, Position};
pub use game::Game;
pub use legacy::SharkPosition;
pub use search::{Analysis, RootOrdering, SearchLimits, Searcher, StopReason};
