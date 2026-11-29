//! Small-source layout inspection: record/table bytes and retained file capacity.
//! This diagnostic refuses boards above 3, more than 256 shards/one million rows,
//! and files above 64 MiB. It neither compacts nor verifies Bellman values.
use redb::{ReadableTable, ReadableTableMetadata, TableDefinition};
use shark_store::{MutableOpenLimits, Phase, ShardedPositionStore};
use std::{env, path::PathBuf};

fn main() -> shark_store::Result<()> {
    let path = PathBuf::from(env::args().nth(1).ok_or("mutable_stats DIRECTORY")?);
    let source = ShardedPositionStore::open(&path, MutableOpenLimits::default())?;
    let status = source.status()?;
    if source.board_size().side() > 3
        || status.source.phase != Phase::Complete
        || status.pending
        || status.source.states > 1_000_000
        || status.shards > 256
    {
        return Err("inspection needs a complete small source within its row/shard caps".into());
    }
    drop(source);
    let control_path = path.join("control.r818db");
    if control_path.metadata()?.len() > 64 << 20 {
        return Err("inspection control file exceeds 64 MiB".into());
    }
    let control = redb::Database::builder()
        .set_cache_size(1 << 20)
        .open(&control_path)?;
    let tx = control.begin_read()?;
    let parts = tx.open_table(TableDefinition::<&[u8], &[u8]>::new(
        "r818_mutable_parts_v1",
    ))?;
    let mut routes = Vec::new();
    for item in parts.iter()? {
        let (key, _) = item?;
        let part: [u8; 3] = key.value().try_into()?;
        routes.push(part);
    }
    drop(parts);
    drop(tx);
    drop(control);
    let (mut count, mut payload, mut occupied, mut fragmented, mut file_bytes, mut allocated) =
        (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    let mut maximum_file = 0u64;
    for part in &routes {
        let file = path
            .join("parts")
            .join(format!("{:02x}", part[0]))
            .join(format!(
                "{:04x}.r818ms",
                u16::from_be_bytes([part[1], part[2]])
            ));
        if file.metadata()?.len() > 64 << 20 {
            return Err("inspection shard exceeds 64 MiB".into());
        }
        let db = redb::Database::builder()
            .set_cache_size(1 << 20)
            .open(&file)?;
        let tx = db.begin_read()?;
        let rows = tx.open_table(TableDefinition::<&[u8], u8>::new("r818_mutable_rows_v1"))?;
        if count + rows.len()? > 1_000_000 {
            return Err("inspection row cap exceeded".into());
        }
        count += rows.len()?;
        for item in rows.iter()? {
            let (key, _) = item?;
            payload += key.value().len() as u64 + 1;
        }
        let table = rows.stats()?;
        occupied += table.stored_bytes() + table.metadata_bytes();
        fragmented += table.fragmented_bytes();
        allocated += (table.leaf_pages() + table.branch_pages()) * 4096;
        drop(rows);
        drop(tx);
        drop(db);
        let bytes = file.metadata()?.len();
        file_bytes += bytes;
        maximum_file = maximum_file.max(bytes);
    }
    if count != status.source.states || routes.len() as u64 != status.shards {
        return Err("inspection count differs from source checkpoint".into());
    }
    let control_bytes = control_path.metadata()?.len();
    println!(
        "{{\"backend\":\"mutable-position-shards-v1\",\"states\":{count},\"shards\":{},\"stored_key_value_bytes\":{payload},\"rows_table_occupied_bytes\":{occupied},\"rows_table_fragmented_bytes\":{fragmented},\"rows_table_allocated_4k_page_bytes\":{allocated},\"control_file_bytes_after_close\":{control_bytes},\"shard_file_bytes_after_close\":{file_bytes},\"max_shard_file_bytes_after_close\":{maximum_file},\"total_file_bytes_after_close\":{}}}",
        routes.len(),
        control_bytes + file_bytes
    );
    Ok(())
}
