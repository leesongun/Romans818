use super::{index, *};
use crate::{
    WorkLimits,
    solve::{Control, evaluate},
};
use shark_engine::{
    Error,
    topology::census::{ExactGraphSource, GraphProbe, ReducedValue},
};

impl PositionStore {
    /// Only fully verified databases serve exact scores. Recompute the local
    /// Bellman maximum to validate the score and recover an optimal action.
    pub fn probe(&self, graph: Graph) -> Result<Option<GraphProbe>> {
        let c = &self.config.graph;
        let maximum = c.root.graph()?;
        if graph.edge_count() > self.max_probe_edges()
            || ((graph.coins() > maximum.coins() || graph.edge_count() > maximum.edge_count())
                && (c.normalization == Normalization::None
                    || shark_engine::topology::capture::forced_move(graph).is_none()))
        {
            return Ok(None);
        }
        let core = c.normalization.apply(graph, c.branches);
        if !core.complete {
            return Ok(None);
        }
        let transaction = self.db.begin_read()?;
        let metadata = transaction.open_table(META)?;
        let p = Progress::decode(
            metadata
                .get(1)?
                .ok_or("missing position-store checkpoint")?
                .value(),
        )?;
        Epoch::read(&metadata)?.validate(&self.config, &p)?;
        if p.phase != Phase::Complete {
            return Err("position store has not completed verification".into());
        }
        let states = transaction.open_multimap_table(STATES)?;
        let Some(row) = index::lookup(&states, &self.config, core.key)? else {
            return Ok(None);
        };
        let value = row
            .value
            .ok_or("unsolved value in completed position store")?;
        let limits = WorkLimits {
            time: None,
            work: u64::MAX,
            transitions: u64::MAX,
            ..WorkLimits::default()
        };
        let mut control = Control::new(&limits);
        let computed = evaluate(
            c,
            core.key,
            |child| {
                Ok(index::lookup(&states, &self.config, child)?
                    .and_then(|r| r.value)
                    .map(|value| ReducedValue { value, best: None }))
            },
            Some(ReducedValue { value, best: None }),
            &mut control,
        )?
        .ok_or("position-store probe exceeded its labeling budget")?;
        let best = core
            .first
            .or_else(|| computed.best.and_then(|action| core.map_action(action)));
        if graph.coins() != 0 && best.is_none() {
            return Err("position-store action mapping failed".into());
        }
        Ok(Some(GraphProbe {
            value: value + i16::from(core.captures),
            best,
            canonical_key: core.key,
            prefix_captures: core.captures,
        }))
    }
}
impl ExactGraphSource for PositionStore {
    fn max_probe_edges(&self) -> u8 {
        self.config
            .graph
            .root
            .graph()
            .expect("validated root")
            .edge_count()
            + if self.normalization() == Normalization::None {
                0
            } else {
                25
            }
    }
    fn probe(&self, graph: Graph) -> std::result::Result<Option<GraphProbe>, Error> {
        self.probe(graph)
            .map_err(|error| Error::new(format!("position store: {error}")))
    }
}
