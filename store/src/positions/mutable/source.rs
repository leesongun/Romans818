use super::*;
use shark_engine::{
    Error,
    topology::census::{ExactGraphSource, GraphProbe, ReducedValue},
};
impl ShardedPositionStore {
    pub fn probe(&self, graph: Graph) -> Result<Option<GraphProbe>> {
        let p = self.require_clean()?;
        if p.phase != Phase::Complete {
            return Err("mutable shards have not completed verification".into());
        }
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
        let Some(row) = self.lookup(core.key)? else {
            return Ok(None);
        };
        let value = row
            .value
            .ok_or("unsolved value in complete mutable shards")?;
        let limits = WorkLimits {
            time: None,
            work: u64::MAX,
            transitions: u64::MAX,
            ..Default::default()
        };
        let mut control = Control::new(&limits);
        let computed = evaluate(
            c,
            core.key,
            |child| {
                Ok(self
                    .lookup(child)?
                    .and_then(|r| r.value)
                    .map(|value| ReducedValue { value, best: None }))
            },
            Some(ReducedValue { value, best: None }),
            &mut control,
        )?
        .ok_or("mutable probe exceeded its labeling budget")?;
        let best = core
            .first
            .or_else(|| computed.best.and_then(|m| core.map_action(m)));
        if graph.coins() != 0 && best.is_none() {
            return Err("mutable optimal action mapping failed".into());
        }
        Ok(Some(GraphProbe {
            value: value + i16::from(core.captures),
            best,
            canonical_key: core.key,
            prefix_captures: core.captures,
        }))
    }
}
impl ExactGraphSource for ShardedPositionStore {
    fn max_probe_edges(&self) -> u8 {
        self.config
            .graph
            .root
            .graph()
            .expect("validated mutable root")
            .edge_count()
            + if self.normalization() == Normalization::None {
                0
            } else {
                25
            }
    }
    fn probe(&self, graph: Graph) -> std::result::Result<Option<GraphProbe>, Error> {
        self.probe(graph)
            .map_err(|e| Error::new(format!("mutable shards: {e}")))
    }
}
