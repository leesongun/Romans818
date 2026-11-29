use super::{format::*, *};
use redb::ReadableMultimapTable;
use std::ops::Bound::{Excluded, Unbounded};

/// Hashes only select a candidate bucket. Each candidate is reconstructed and
/// compared using all 380 graph-identity bits before a value may be returned.
pub(super) fn lookup(
    states: &impl ReadableMultimapTable<&'static [u8], &'static [u8]>,
    config: &Identity,
    key: GraphKey,
) -> Result<Option<Row>> {
    let bucket = config.bucket(key);
    let mut found = None;
    for value in states.get(bucket.as_slice())? {
        let value = value?;
        let row = config.decode_row(bucket, value.value())?;
        if row.canonical.key == key {
            if found.is_some() {
                return Err("duplicate graph identity in position-store bucket".into());
            }
            found = Some(row);
        }
    }
    Ok(found)
}

pub(super) fn next(
    states: &impl ReadableMultimapTable<&'static [u8], &'static [u8]>,
    config: &Identity,
    p: &Progress,
) -> Result<Option<Row>> {
    let descending = p.phase == Phase::Census;
    if let Some(c) = p.cursor {
        let (bucket, rank) = cursor(&c)?;
        let mut values = states.get(bucket.as_slice())?;
        loop {
            let value = if descending {
                values.next_back()
            } else {
                values.next()
            };
            let Some(value) = value else { break };
            let value = value?;
            let other = config.rank(bucket, value.value())?;
            if if descending {
                other < rank
            } else {
                other > rank
            } {
                return Ok(Some(config.decode_row(bucket, value.value())?));
            }
        }
    }
    let entry = if let Some(c) = &p.cursor {
        if descending {
            states
                .range::<&[u8]>((Unbounded, Excluded(&c[..9])))?
                .next_back()
        } else {
            states
                .range::<&[u8]>((Excluded(&c[..9]), Unbounded))?
                .next()
        }
    } else if descending {
        states.iter()?.next_back()
    } else {
        states.iter()?.next()
    };
    let Some(entry) = entry else { return Ok(None) };
    let (key, mut values) = entry?;
    let value = if descending {
        values.next_back()
    } else {
        values.next()
    }
    .ok_or("empty position-store bucket")??;
    Ok(Some(
        config.decode_row(key.value().try_into()?, value.value())?,
    ))
}
