//! Bounded layout inspection for small calibration files, optionally compacting
//! a copy. Counts allocated tree data separately from spare file capacity.
use redb::{ReadableMultimapTable, ReadableTable, ReadableTableMetadata, TableStats};
use std::{env, fs, path::PathBuf};

fn stats(db: &redb::Database, positions: bool) -> shark_store::Result<(u64, u64, TableStats)> {
    let tx = db.begin_read()?;
    let (count, payload, stats) = if positions {
        let table = tx.open_multimap_table(redb::MultimapTableDefinition::<&[u8], &[u8]>::new(
            "r818_position_states_v1",
        ))?;
        if table.len()? > 1_000_000 {
            return Err("layout inspection is capped at one million records".into());
        }
        let mut payload = 0;
        for entry in table.iter()? {
            let (key, values) = entry?;
            payload += key.value().len() as u64;
            for value in values {
                payload += value?.value().len() as u64;
            }
        }
        (table.len()?, payload, table.stats()?)
    } else {
        let table = tx.open_table(redb::TableDefinition::<&[u8], &[u8]>::new(
            "r818_graph_states_v1",
        ))?;
        if table.len()? > 1_000_000 {
            return Err("layout inspection is capped at one million records".into());
        }
        let mut payload = 0;
        for entry in table.iter()? {
            let (key, value) = entry?;
            payload += (key.value().len() + value.value().len()) as u64;
        }
        (table.len()?, payload, table.stats()?)
    };
    Ok((count, payload, stats))
}

fn main() -> shark_store::Result<()> {
    let mut args = env::args().skip(1);
    let path = PathBuf::from(
        args.next()
            .ok_or("storage_stats FILE [--positions] [--compact]")?,
    );
    let mut positions = false;
    let mut compact = false;
    for arg in args {
        match arg.as_str() {
            "--positions" => positions = true,
            "--compact" => compact = true,
            _ => return Err(format!("unknown option {arg}").into()),
        }
    }
    let before = fs::metadata(&path)?.len();
    if before > 64 << 20 {
        return Err("layout inspection is capped at 64 MiB files".into());
    }
    let mut db = redb::Database::builder()
        .set_cache_size(1 << 20)
        .open(&path)?;
    stats(&db, positions)?; // Validate the record cap before optional compaction.
    let compacted = compact && db.compact()?;
    let (count, payload, table) = stats(&db, positions)?;
    drop(db);
    println!(
        "{{\"backend\":\"{}\",\"states\":{count},\"stored_key_value_bytes\":{payload},\"redb_stored_bytes_field\":{},\"redb_metadata_bytes_field\":{},\"table_occupied_bytes\":{},\"table_fragmented_bytes\":{},\"leaf_pages\":{},\"branch_pages\":{},\"tree_height\":{},\"compacted\":{compacted},\"file_bytes_before_open\":{before},\"file_bytes_after_close\":{}}}",
        if positions {
            "position-store-v1"
        } else {
            "graph-store-v1"
        },
        table.stored_bytes(),
        table.metadata_bytes(),
        table.stored_bytes() + table.metadata_bytes(),
        table.fragmented_bytes(),
        table.leaf_pages(),
        table.branch_pages(),
        table.tree_height(),
        fs::metadata(&path)?.len()
    );
    Ok(())
}
