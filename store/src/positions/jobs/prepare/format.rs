use super::*;

#[derive(Clone)]
pub(super) struct Context {
    pub template: Header,
    pub volume_bytes: u64,
    pub index_bytes: u64,
    pub task_states: u64,
    pub census: u64,
    pub anchor_solved: u64,
    pub anchor: Option<DiskKey>,
}
fn put(b: &mut [u8], i: usize, n: u64) {
    b[i..i + 8].copy_from_slice(&n.to_le_bytes());
}
fn num(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().unwrap())
}
impl Context {
    pub fn encode(&self) -> [u8; 384] {
        let mut b = [0; 384];
        b[..8].copy_from_slice(b"R818BP01");
        b[8..12].copy_from_slice(&1u32.to_le_bytes());
        b[12..16].copy_from_slice(&384u32.to_le_bytes());
        b[16..168].copy_from_slice(&self.template.config.encode());
        b[168..184].copy_from_slice(&self.template.generation);
        put(&mut b, 184, self.template.epoch);
        b[192] = self.template.layer;
        b[193] = self.template.bits;
        b[194] = u8::from(self.anchor.is_some());
        for (i, n) in [
            (200, self.task_states),
            (208, self.volume_bytes),
            (216, self.index_bytes),
            (224, self.census),
            (232, self.anchor_solved),
        ] {
            put(&mut b, i, n);
        }
        b[240..289].copy_from_slice(&self.anchor.unwrap_or([0; 49]));
        let crc = checksum::update(0, &b[..376]);
        put(&mut b, 376, crc);
        b
    }
    pub fn decode(b: &[u8], branches: u64) -> Result<Self> {
        if b.len() != 384
            || &b[..8] != b"R818BP01"
            || u32::from_le_bytes(b[8..12].try_into()?) != 1
            || u32::from_le_bytes(b[12..16].try_into()?) != 384
            || b[194] > 1
            || b[195..200].iter().chain(&b[289..376]).any(|v| *v != 0)
            || checksum::update(0, &b[..376]) != num(b, 376)
        {
            return Err("invalid preparation context".into());
        }
        let config = Identity::decode(&b[16..168])?;
        config.validate(branches)?;
        let c = Self {
            template: Header {
                kind: Kind::Job,
                config,
                generation: b[168..184].try_into()?,
                epoch: num(b, 184),
                layer: b[192],
                bits: b[193],
                prefix: 0,
                states: 0,
                ordinal: 0,
                payload_crc: 0,
                job_header_crc: 0,
                job_payload_crc: 0,
                transitions: 0,
            },
            task_states: num(b, 200),
            volume_bytes: num(b, 208),
            index_bytes: num(b, 216),
            census: num(b, 224),
            anchor_solved: num(b, 232),
            anchor: if b[194] == 1 {
                Some(b[240..289].try_into()?)
            } else {
                None
            },
        };
        let h = &c.template;
        if (h.epoch == 0) != (h.config.version == 1)
            || h.layer > h.config.graph.root.graph()?.edge_count()
            || h.bits > 16
            || h.bits > h.config.hash_bits
            || c.task_states == 0
            || !(544..=1 << 40).contains(&c.volume_bytes)
            || c.index_bytes < INDEX
            || c.census == 0
            || c.anchor_solved >= c.census
            || (c.anchor_solved != 0) != c.anchor.is_some()
            || c.anchor.is_none() && b[240..289].iter().any(|b| *b != 0)
        {
            return Err("invalid preparation context bounds".into());
        }
        if let Some(cursor) = c.anchor {
            validate_cursor(&c, &cursor, false)?;
        }
        Ok(c)
    }
    pub fn matches(&self, options: &PrepareOptions) -> bool {
        self.volume_bytes == options.export.volume_bytes
            && self.index_bytes == options.export.index_scratch_bytes
            && self.task_states == options.export.jobs.task_states
            && self.template.bits == options.export.jobs.partition_bits
    }
}
fn validate_cursor(c: &Context, k: &DiskKey, layer: bool) -> Result<()> {
    let (bucket, rank) = crate::positions::format::cursor(k)?;
    if bucket[0] > c.template.layer
        || (layer && bucket[0] != c.template.layer)
        || rank
            >= shark_engine::tablebase::index::combinations(
                c.template.config.size.edge_count(),
                bucket[0],
            )
    {
        return Err("invalid preparation cursor".into());
    }
    Ok(())
}
#[derive(Clone)]
pub(super) struct Active {
    pub header: BundleHeader,
    pub task: Option<Task>,
    pub used: u64,
    pub max_task: u64,
    pub data_len: u64,
}
#[derive(Clone, Default)]
pub(super) struct Checkpoint {
    pub done: bool,
    pub sealing: bool,
    pub final_volume: bool,
    pub rows: u64,
    pub jobs: u64,
    pub sealed_rows: u64,
    pub sealed_jobs: u64,
    pub volumes: u64,
    pub sealed_bytes: u64,
    pub max_task: u64,
    pub max_volume: u64,
    pub peak_index: u64,
    pub copied: u64,
    pub last: Option<DiskKey>,
    pub published: Option<DiskKey>,
    pub active: Option<Active>,
}
impl Checkpoint {
    pub fn encode(&self, c: &Context) -> [u8; 640] {
        let mut b = [0; 640];
        b[..8].copy_from_slice(b"R818BC01");
        b[8] = u8::from(self.done);
        b[9] = u8::from(self.active.is_some());
        b[10] = u8::from(self.sealing);
        b[11] = u8::from(self.last.is_some());
        b[12] = u8::from(self.published.is_some());
        b[13] = u8::from(self.final_volume);
        for (i, n) in [
            (16, self.rows),
            (24, self.jobs),
            (32, self.sealed_rows),
            (40, self.sealed_jobs),
            (48, self.volumes),
            (56, self.sealed_bytes),
            (64, self.max_task),
            (72, self.max_volume),
            (80, self.peak_index),
            (88, self.copied),
        ] {
            put(&mut b, i, n);
        }
        b[96..145].copy_from_slice(&self.last.unwrap_or([0; 49]));
        b[145..194].copy_from_slice(&self.published.unwrap_or([0; 49]));
        if let Some(a) = &self.active {
            for (i, n) in [
                (208, a.header.first),
                (216, a.header.jobs),
                (224, a.header.states),
                (232, a.header.index_crc),
                (240, a.used),
                (248, a.max_task),
                (256, a.data_len),
                (264, a.header.index),
            ] {
                put(&mut b, i, n);
            }
            if let Some(task) = &a.task {
                b[272] = 1;
                let mut h = task.header.clone();
                h.payload_crc = task.crc;
                b[280..536].copy_from_slice(&h.encode());
                put(&mut b, 536, task.start);
            }
        }
        let crc = checksum::update(checksum::update(0, &c.encode()), &b[..632]);
        put(&mut b, 632, crc);
        b
    }
    pub fn decode(b: &[u8], c: &Context) -> Result<Self> {
        if b.len() != 640
            || &b[..8] != b"R818BC01"
            || b[8..14].iter().any(|v| *v > 1)
            || b[14..16]
                .iter()
                .chain(&b[194..208])
                .chain(&b[273..280])
                .chain(&b[544..632])
                .any(|v| *v != 0)
            || b[272] > 1
            || checksum::update(checksum::update(0, &c.encode()), &b[..632]) != num(b, 632)
        {
            return Err("invalid preparation checkpoint".into());
        }
        let mut p = Self {
            done: b[8] == 1,
            sealing: b[10] == 1,
            final_volume: b[13] == 1,
            rows: num(b, 16),
            jobs: num(b, 24),
            sealed_rows: num(b, 32),
            sealed_jobs: num(b, 40),
            volumes: num(b, 48),
            sealed_bytes: num(b, 56),
            max_task: num(b, 64),
            max_volume: num(b, 72),
            peak_index: num(b, 80),
            copied: num(b, 88),
            last: if b[11] == 1 {
                Some(b[96..145].try_into()?)
            } else {
                None
            },
            published: if b[12] == 1 {
                Some(b[145..194].try_into()?)
            } else {
                None
            },
            active: None,
        };
        if b[9] == 1 {
            let task = if b[272] == 1 {
                let mut h = [0; HEADER];
                h.copy_from_slice(&b[280..536]);
                let states = num(&h, 192);
                let width = c.template.config.width(c.template.layer) as u64;
                let length = states
                    .checked_mul(width)
                    .and_then(|n| n.checked_add(HEADER as u64))
                    .ok_or("preparation task size overflow")?;
                let header = Header::decode(h, length, c.template.config.graph.branches)?;
                Some(Task {
                    crc: header.payload_crc,
                    header,
                    start: num(b, 536),
                })
            } else {
                if b[280..544].iter().any(|v| *v != 0) {
                    return Err("unexpected preparation task data".into());
                }
                None
            };
            p.active = Some(Active {
                header: BundleHeader {
                    template: c.template.clone(),
                    first: num(b, 208),
                    jobs: num(b, 216),
                    states: num(b, 224),
                    index_crc: num(b, 232),
                    index: num(b, 264),
                    bytes: if p.sealing { num(b, 240) } else { 0 },
                },
                task,
                used: num(b, 240),
                max_task: num(b, 248),
                data_len: num(b, 256),
            });
        } else if b[208..544].iter().any(|v| *v != 0) {
            return Err("unexpected active preparation data".into());
        }
        if p.sealed_rows > p.rows
            || p.sealed_jobs > p.jobs
            || p.volumes > p.sealed_jobs
            || p.jobs > p.rows
            || p.rows > c.census - c.anchor_solved
            || (p.rows != 0) != p.last.is_some()
            || (p.sealed_rows != 0) != p.published.is_some()
            || p.max_task > c.task_states
            || p.max_volume > c.volume_bytes
            || p.peak_index > c.index_bytes
            || p.last.is_none() && b[96..145].iter().any(|v| *v != 0)
            || p.published.is_none() && b[145..194].iter().any(|v| *v != 0)
            || p.final_volume && !p.sealing
        {
            return Err("preparation counters disagree".into());
        }
        for k in [p.last, p.published].into_iter().flatten() {
            validate_cursor(c, &k, true)?;
            if c.anchor.is_some_and(|a| k <= a) {
                return Err("preparation cursor precedes its anchor".into());
            }
        }
        if p.published.zip(p.last).is_some_and(|(a, b)| a > b) {
            return Err("preparation publication cursor exceeds prepared data".into());
        }
        if let Some(a) = &p.active {
            let tasks = a
                .header
                .jobs
                .checked_add(u64::from(a.task.is_some()))
                .ok_or("preparation task count overflow")?;
            let rows = a
                .header
                .states
                .checked_add(a.task.as_ref().map(|t| t.header.states).unwrap_or(0))
                .ok_or("preparation row count overflow")?;
            let expected = u128::from(HEADER as u64)
                + u128::from(tasks) * (HEADER as u128 + u128::from(INDEX))
                + u128::from(rows) * c.template.width() as u128;
            if p.done
                || a.header.first != p.sealed_jobs
                || tasks != p.jobs - p.sealed_jobs
                || rows != p.rows - p.sealed_rows
                || tasks == 0
                || tasks > rows
                || expected != u128::from(a.used)
                || a.used > c.volume_bytes
                || tasks.checked_mul(INDEX).is_none_or(|n| n > c.index_bytes)
                || a.max_task > c.task_states
                || p.sealing
                    && (a.task.is_some()
                        || a.header.index != a.used - a.header.jobs * INDEX
                        || p.copied > a.header.jobs * INDEX
                        || a.data_len != a.header.index + p.copied)
                || !p.sealing
                    && (p.copied != 0
                        || a.header.index != 0
                        || a.data_len != a.used - tasks * INDEX)
            {
                return Err("invalid active preparation layout".into());
            }
            if let Some(t) = &a.task {
                let h = &t.header;
                let template = &c.template;
                if h.kind != Kind::Job
                    || h.config != template.config
                    || h.generation != template.generation
                    || h.epoch != template.epoch
                    || h.layer != template.layer
                    || h.bits != template.bits
                    || h.states > c.task_states
                    || h.ordinal != a.header.first + a.header.jobs
                    || t.start < HEADER as u64
                    || t.start.checked_add(h.file_bytes()?) != Some(a.data_len)
                {
                    return Err("preparation task disagrees with its context".into());
                }
            }
        } else if p.rows != p.sealed_rows
            || p.jobs != p.sealed_jobs
            || p.last != p.published
            || p.sealing
            || p.copied != 0
        {
            return Err("unsealed data without a preparation volume".into());
        }
        Ok(p)
    }
    pub fn artifact_bound(&self) -> u128 {
        u128::from(self.sealed_bytes)
            + u128::from(self.active.as_ref().map(|a| a.used).unwrap_or(0))
            + (u128::from(self.volumes) + u128::from(self.active.is_some())) * 26
            + MANIFEST_RESERVE as u128
    }
}
