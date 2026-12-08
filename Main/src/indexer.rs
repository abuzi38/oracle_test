//! Short, read-only snapshots of the Indexer's current projection.
use anyhow::{Context, Result, ensure};
use kaspa_consensus_core::tx::TransactionOutpoint;
use oracle_node::fifty::{ChainCell, Origin};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::{path::Path, time::Duration};

const MAX_JOBS: usize = 100_000;
const MAX_ROW_BYTES: usize = 4 * 1024 * 1024;

pub struct IndexerReader {
    db: Connection,
}

#[derive(Debug)]
pub struct IndexerSnapshot {
    pub cursor: String,
    pub jobs: Vec<JobRecord>,
}

#[derive(Debug, Clone)]
pub struct JobRecord {
    pub id: String,
    pub phase: u8,
    pub manifest: Value,
    pub cell: ChainCell,
    pub origin: Origin,
    pub pledge: ChainCell,
    pub token: ChainCell,
    pub current_outpoint: TransactionOutpoint,
    pub raw: Value,
}

impl IndexerReader {
    pub fn open(path: &Path) -> Result<Self> {
        ensure!(path.is_file(), "Indexer database is unavailable");
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(Duration::from_secs(2))?;
        db.pragma_update(None, "query_only", "ON")?;
        let version: String = db
            .query_row(
                "SELECT value FROM meta WHERE key='schema_version'",
                [],
                |r| r.get(0),
            )
            .context("Indexer schema version is missing")?;
        ensure!(version == "1", "unsupported Indexer schema version");
        Ok(Self { db })
    }

    pub fn snapshot(&mut self) -> Result<IndexerSnapshot> {
        let tx = self.db.transaction()?;
        let version: String = tx
            .query_row(
                "SELECT value FROM meta WHERE key='schema_version'",
                [],
                |r| r.get(0),
            )
            .context("Indexer schema version is missing")?;
        ensure!(version == "1", "unsupported Indexer schema version");
        let cursor: String = tx
            .query_row("SELECT value FROM meta WHERE key='cursor'", [], |r| {
                r.get(0)
            })
            .context("Indexer cursor is missing")?;
        ensure!(hex32(&cursor), "invalid Indexer cursor");
        let jobs = {
            let mut query = tx.prepare("SELECT id,phase,value FROM jobs ORDER BY id")?;
            let rows = query.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
            let mut jobs = Vec::new();
            for row in rows {
                ensure!(
                    jobs.len() < MAX_JOBS,
                    "Indexer job snapshot exceeds capacity"
                );
                let (id, phase, value) = row?;
                ensure!(
                    value.len() <= MAX_ROW_BYTES,
                    "Indexer job row exceeds capacity"
                );
                jobs.push(JobRecord::parse(&id, phase, &value)?);
            }
            jobs
        };
        tx.commit()?;
        Ok(IndexerSnapshot { cursor, jobs })
    }
}

impl JobRecord {
    fn parse(id: &str, phase: i64, data: &str) -> Result<Self> {
        ensure!(hex32(id), "invalid Indexer job ID");
        ensure!(
            matches!(phase, 0 | 1),
            "Indexer contains unavailable job phase"
        );
        let raw: Value = serde_json::from_str(data)?;
        ensure!(raw["id"] == id, "Indexer job ID differs from row key");
        ensure!(
            raw["phase"] == phase,
            "Indexer job phase differs from row phase"
        );
        let manifest = raw["manifest"].clone();
        ensure!(manifest.is_object(), "Indexer job manifest is missing");
        ensure!(
            matches!(
                manifest["profile"].as_str(),
                Some("oracle-fifty-atomic/2" | "oracle-fifty-atomic/3")
            ),
            "unsupported Indexer job profile"
        );
        let cell: ChainCell = serde_json::from_value(raw["_cell"].clone())
            .context("Indexer job cell is missing or malformed")?;
        let origin: Origin = serde_json::from_value(raw["_origin"].clone())
            .context("Indexer job origin is missing or malformed")?;
        let pledge: ChainCell = serde_json::from_value(raw["_pledge"].clone())
            .context("Indexer pledge cell is missing or malformed")?;
        let token: ChainCell = serde_json::from_value(raw["_token"].clone())
            .context("Indexer token cell is missing or malformed")?;
        ensure!(
            cell.id()?.to_string() == id,
            "Indexer job covenant ID differs"
        );
        let point = &raw["current_outpoint"];
        ensure!(
            point["transactionId"] == cell.outpoint.transaction_id.to_string()
                && point["index"] == cell.outpoint.index,
            "Indexer job outpoint differs from cell"
        );
        let current_outpoint = cell.outpoint;
        Ok(Self {
            id: id.into(),
            phase: phase as u8,
            manifest,
            cell,
            origin,
            pledge,
            token,
            current_outpoint,
            raw,
        })
    }
}

fn hex32(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}
