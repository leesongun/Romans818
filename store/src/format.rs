use crate::Result;
use shark_engine::topology::{
    Graph, GraphKey, GraphMove, capture::Normalization, census::ReducedValue,
};

pub(crate) type DiskKey = [u8; 49];
pub(crate) const UNSOLVED: [u8; 4] = [0, 0, 255, 255];

pub(crate) fn fingerprint(graph: GraphKey) -> u64 {
    let mut bytes = [0; 48];
    for (field, word) in bytes.chunks_exact_mut(8).zip(graph.words()) {
        field.copy_from_slice(&word.to_be_bytes());
    }
    shark_engine::checksum::update(0, &bytes)
}

pub(crate) fn key(graph: GraphKey) -> DiskKey {
    let mut bytes = [0; 49];
    bytes[0] = graph
        .graph()
        .expect("internally validated graph key")
        .edge_count();
    for (slot, word) in bytes[1..].chunks_exact_mut(8).zip(graph.words()) {
        slot.copy_from_slice(&word.to_be_bytes());
    }
    bytes
}
fn graph_key(bytes: &[u8]) -> Result<GraphKey> {
    if bytes.len() != 48 {
        return Err("invalid graph-store key length".into());
    }
    let mut words = [0; 6];
    for (slot, field) in words.iter_mut().zip(bytes.chunks_exact(8)) {
        *slot = u64::from_be_bytes(field.try_into()?);
    }
    Ok(GraphKey::from_words(words)?)
}
pub(crate) fn decode_key(bytes: &[u8]) -> Result<GraphKey> {
    if bytes.len() != 49 {
        return Err("invalid graph-store record key length".into());
    }
    let graph = graph_key(&bytes[1..])?;
    if graph.graph()?.edge_count() != bytes[0] {
        return Err("graph-store edge layer disagrees with key".into());
    }
    Ok(graph)
}
pub(crate) fn encode_value(value: ReducedValue) -> [u8; 4] {
    let action = value
        .best
        .map(GraphMove::code)
        .unwrap_or(u16::MAX)
        .to_le_bytes();
    [1, value.value as i8 as u8, action[0], action[1]]
}
pub(crate) fn decode_value(bytes: &[u8], key: GraphKey) -> Result<Option<ReducedValue>> {
    if bytes == UNSOLVED {
        return Ok(None);
    }
    if bytes.len() != 4 || bytes[0] != 1 {
        return Err("invalid graph-store value encoding".into());
    }
    let graph = key.graph()?;
    let value = i16::from(bytes[1] as i8);
    if value.abs() > i16::from(graph.coins()) || (value - i16::from(graph.coins())) % 2 != 0 {
        return Err("graph-store score exceeds its coins or has wrong parity".into());
    }
    let code = u16::from_le_bytes(bytes[2..].try_into()?);
    let best = if code == u16::MAX {
        None
    } else {
        Some(GraphMove::from_code(code).ok_or("invalid graph-store action code")?)
    };
    if let Some(action) = best {
        graph.play(action)?;
    }
    if best.is_some() != (graph.coins() != 0) {
        return Err("graph-store action disagrees with terminal status".into());
    }
    Ok(Some(ReducedValue { value, best }))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Config {
    pub input: GraphKey,
    pub root: GraphKey,
    pub captures: u8,
    pub normalization: Normalization,
    pub branches: u64,
}
impl Config {
    pub fn new(input: Graph, normalization: Normalization, branches: u64) -> Result<Self> {
        let original = input.canonicalize(branches);
        let core = normalization.apply(input, branches);
        if !original.complete || !core.complete {
            return Err("graph-store root exceeded its labeling budget".into());
        }
        Ok(Self {
            input: original.key,
            root: core.key,
            captures: core.captures,
            normalization,
            branches,
        })
    }
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = b"R818GX01".to_vec();
        bytes.push(u8::from(
            self.normalization == Normalization::CapturePrefixes,
        ));
        bytes.push(self.captures);
        bytes.resize(16, 0);
        bytes.extend(self.branches.to_le_bytes());
        for graph in [self.input, self.root] {
            for word in graph.words() {
                bytes.extend(word.to_be_bytes());
            }
        }
        bytes
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != 120
            || &bytes[..8] != b"R818GX01"
            || bytes[8] > 1
            || bytes[10..16].iter().any(|b| *b != 0)
        {
            return Err("invalid graph-store identity/version".into());
        }
        let input = graph_key(&bytes[24..72])?;
        let root = graph_key(&bytes[72..])?;
        if u16::from(input.graph()?.coins())
            != u16::from(root.graph()?.coins()) + u16::from(bytes[9])
        {
            return Err("graph-store root capture gain is invalid".into());
        }
        Ok(Self {
            input,
            root,
            captures: bytes[9],
            normalization: if bytes[8] == 0 {
                Normalization::None
            } else {
                Normalization::CapturePrefixes
            },
            branches: u64::from_le_bytes(bytes[16..24].try_into()?),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Census,
    Solve,
    Verify,
    Complete,
}
impl std::fmt::Display for Phase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Census => "census",
            Self::Solve => "solve",
            Self::Verify => "verify",
            Self::Complete => "complete",
        })
    }
}
#[derive(Clone, Debug)]
pub struct Status {
    pub solve_epoch: u64,
    pub recomputing: bool,
    pub reused_verified_prefix: u64,
    pub phase: Phase,
    pub states: u64,
    pub expanded: u64,
    pub solved: u64,
    pub verified: u64,
    pub transitions: u128,
    pub root_future_margin: Option<i16>,
    pub normalization: Normalization,
    pub cache_bytes: usize,
    pub file_bytes: u64,
    /// All enumerated rows through this edge layer have solved values. They
    /// still require validation when exported if full verification is pending.
    pub solved_prefix_edges: Option<u8>,
}
#[derive(Clone)]
pub(crate) struct Progress {
    pub phase: Phase,
    pub states: u64,
    pub expanded: u64,
    pub solved: u64,
    pub verified: u64,
    pub transitions: u128,
    pub cursor: Option<DiskKey>,
}
impl Progress {
    pub fn new() -> Self {
        Self {
            phase: Phase::Census,
            states: 1,
            expanded: 0,
            solved: 0,
            verified: 0,
            transitions: 0,
            cursor: None,
        }
    }
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = vec![match self.phase {
            Phase::Census => 0,
            Phase::Solve => 1,
            Phase::Verify => 2,
            Phase::Complete => 3,
        }];
        for value in [self.states, self.expanded, self.solved, self.verified] {
            bytes.extend(value.to_le_bytes());
        }
        bytes.extend(self.transitions.to_le_bytes());
        bytes.push(u8::from(self.cursor.is_some()));
        bytes.extend(self.cursor.unwrap_or([0; 49]));
        bytes
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != 99
            || bytes[0] > 3
            || bytes[49] > 1
            || (bytes[49] == 0 && bytes[50..].iter().any(|b| *b != 0))
        {
            return Err("invalid graph-store checkpoint encoding".into());
        }
        let count = |i| {
            u64::from_le_bytes(
                bytes[i..i + 8]
                    .try_into()
                    .expect("validated checkpoint length"),
            )
        };
        let p = Self {
            phase: [Phase::Census, Phase::Solve, Phase::Verify, Phase::Complete]
                [usize::from(bytes[0])],
            states: count(1),
            expanded: count(9),
            solved: count(17),
            verified: count(25),
            transitions: u128::from_le_bytes(bytes[33..49].try_into()?),
            cursor: (bytes[49] == 1).then(|| bytes[50..].try_into().unwrap()),
        };
        if p.states == 0
            || p.expanded > p.states
            || p.solved > p.expanded
            || p.verified > p.solved
            || (p.phase == Phase::Census && p.solved != 0)
            || (p.phase == Phase::Solve && p.verified != 0)
            || (p.phase != Phase::Census && p.expanded != p.states)
            || ([Phase::Verify, Phase::Complete].contains(&p.phase) && p.solved != p.states)
            || (p.phase == Phase::Complete && (p.verified != p.states || p.cursor.is_some()))
        {
            return Err("inconsistent graph-store phase/checkpoint counts".into());
        }
        Ok(p)
    }
}
