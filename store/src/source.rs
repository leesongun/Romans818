use crate::{
    META, Result, STATES, Store, WorkLimits,
    format::*,
    solve::{Control, evaluate},
};
use shark_engine::{
    Error,
    topology::{
        Graph,
        capture::Normalization,
        census::{ExactGraphSource, GraphProbe},
    },
};

impl Store {
    /// A completed store has passed a streamed canonical/closure/Bellman check.
    /// A query additionally rechecks its local maximum and optimal action in
    /// one immutable transaction. Page checksums protect the persisted data.
    pub fn probe(&self, graph: Graph) -> Result<Option<GraphProbe>> {
        let maximum = self.config.root.graph()?;
        if graph.edge_count() > self.max_probe_edges()
            || ((graph.coins() > maximum.coins() || graph.edge_count() > maximum.edge_count())
                && (self.config.normalization == Normalization::None
                    || shark_engine::topology::capture::forced_move(graph).is_none()))
        {
            return Ok(None);
        }
        let core = self.config.normalization.apply(graph, self.config.branches);
        if !core.complete {
            return Ok(None);
        }
        let transaction = self.db.begin_read()?;
        let metadata = transaction.open_table(META)?;
        let p = Progress::decode(
            metadata
                .get(1)?
                .ok_or("missing graph-store checkpoint")?
                .value(),
        )?;
        if p.phase != Phase::Complete {
            return Err("graph store has not completed verification".into());
        }
        let states = transaction.open_table(STATES)?;
        let Some(record) = states.get(key(core.key).as_slice())? else {
            return Ok(None);
        };
        let value = decode_value(record.value(), core.key)?
            .ok_or("unsolved value in completed graph store")?;
        let limits = WorkLimits {
            time: None,
            work: u64::MAX,
            transitions: u64::MAX,
            ..WorkLimits::default()
        };
        let mut control = Control::new(&limits);
        evaluate(
            &self.config,
            core.key,
            |child| {
                states
                    .get(key(child).as_slice())?
                    .map(|v| decode_value(v.value(), child))
                    .transpose()
                    .map(Option::flatten)
            },
            Some(value),
            &mut control,
        )?
        .ok_or("graph-store probe exceeded its labeling budget")?;
        let best = if let Some(first) = core.first {
            Some(first)
        } else {
            value.best.and_then(|action| core.map_action(action))
        };
        if graph.coins() != 0 && best.is_none() {
            return Err("graph-store action mapping failed".into());
        }
        Ok(Some(GraphProbe {
            value: value.value + i16::from(core.captures),
            best,
            canonical_key: core.key,
            prefix_captures: core.captures,
        }))
    }
}
impl ExactGraphSource for Store {
    fn max_probe_edges(&self) -> u8 {
        self.config
            .root
            .graph()
            .expect("validated root")
            .edge_count()
            + if self.config.normalization == Normalization::None {
                0
            } else {
                25
            }
    }
    fn probe(&self, graph: Graph) -> std::result::Result<Option<GraphProbe>, Error> {
        self.probe(graph)
            .map_err(|error| Error::new(format!("graph store: {error}")))
    }
}
