//! Short, read-only snapshots of the Indexer's current projection.
use anyhow::{Context, Result, ensure};
use kaspa_consensus_core::tx::TransactionOutpoint;
use oracle_node::fifty::{ChainCell, Origin};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::Value;
use std::{path::Path, time::Duration};

#[derive(Debug)]
pub struct IndexerProjectionChanged;

impl std::fmt::Display for IndexerProjectionChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Indexer jobs changed during pagination")
    }
}

impl std::error::Error for IndexerProjectionChanged {}

const MAX_JOBS: usize = 100_000;
const DUE_SQL: &str = "SELECT id,phase,value FROM jobs WHERE json_extract(value, '$.manifest.query_at') <= ?1 ORDER BY id";
const MAX_ROW_BYTES: usize = 4 * 1024 * 1024;

pub struct IndexerReader {
    db: Connection,
}

#[derive(Debug)]
pub struct IndexerSnapshot {
    pub cursor: String,
    pub jobs: Vec<JobRecord>,
    pub open_ids: std::collections::BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionVersion {
    pub cursor: String,
    pub revision: Option<u64>,
}

impl ProjectionVersion {
    /// A legacy Indexer without revisions uses the cursor as a conservative fallback.
    pub fn same_jobs(&self, other: &Self) -> bool {
        match (self.revision, other.revision) {
            (Some(a), Some(b)) => a == b,
            (None, None) => self.cursor == other.cursor,
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DueJob {
    pub id: String,
    pub phase: u8,
    pub head: String,
    pub query_at: u64,
    /// First accepted observation in milliseconds; zero for legacy or malformed rows.
    pub first_seen_ms: u64,
}

#[derive(Debug)]
pub struct DuePage {
    pub version: ProjectionVersion,
    pub rows: Vec<DueJob>,
    /// Opaque `(first_seen_ms, id)` key for the next page.
    pub next: Option<String>,
}

fn parse_due_cursor(cursor: Option<&str>) -> Result<(u64, &str)> {
    let Some(cursor) = cursor else {
        return Ok((0, ""));
    };
    let (time, id) = cursor
        .split_once(':')
        .context("invalid Indexer due cursor")?;
    ensure!(
        time.len() == 20 && time.bytes().all(|byte| byte.is_ascii_digit()) && hex32(id),
        "invalid Indexer due cursor"
    );
    let time = time
        .parse::<u64>()
        .context("invalid Indexer due cursor time")?;
    ensure!(
        time <= i64::MAX as u64,
        "Indexer due cursor time exceeds SQLite range"
    );
    Ok((time, id))
}

pub(crate) fn due_cursor(row: &DueJob) -> String {
    format!("{:020}:{}", row.first_seen_ms, row.id)
}

fn projection_version(db: &Connection) -> Result<ProjectionVersion> {
    let cursor: String = db.query_row("SELECT value FROM meta WHERE key='cursor'", [], |row| {
        row.get(0)
    })?;
    ensure!(hex32(&cursor), "invalid Indexer cursor");
    let revision: Option<String> = db
        .query_row(
            "SELECT value FROM meta WHERE key='jobs_revision'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let revision = revision
        .map(|value| value.parse::<u64>())
        .transpose()
        .context("invalid Indexer jobs revision")?;
    Ok(ProjectionVersion { cursor, revision })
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

    pub fn version(&mut self) -> Result<ProjectionVersion> {
        let tx = self.db.transaction()?;
        let version = projection_version(&tx)?;
        tx.commit()?;
        Ok(version)
    }

    /// Only IDs are needed for observation retention; avoid parsing job payloads.
    pub fn open_ids(&mut self) -> Result<std::collections::BTreeSet<String>> {
        let tx = self.db.transaction()?;
        let ids = {
            let mut query = tx.prepare("SELECT id FROM jobs ORDER BY id")?;
            let mut ids = std::collections::BTreeSet::new();
            for id in query.query_map([], |row| row.get::<_, String>(0))? {
                ids.insert(id?);
                ensure!(ids.len() <= MAX_JOBS, "Indexer job ID set exceeds capacity");
            }
            ids
        };
        tx.commit()?;
        Ok(ids)
    }

    /// Reads one bounded page under one SQLite snapshot, ordered by first acceptance.
    pub fn due_page(
        &mut self,
        now: u64,
        after: Option<&str>,
        limit: usize,
        expected: Option<&ProjectionVersion>,
    ) -> Result<DuePage> {
        ensure!((1..=1000).contains(&limit), "invalid Indexer page size");
        let (after_time, after_id) = parse_due_cursor(after)?;
        let tx = self.db.transaction()?;
        let version = projection_version(&tx)?;
        if let Some(expected) = expected {
            if !expected.same_jobs(&version) {
                return Err(IndexerProjectionChanged.into());
            }
        }
        let rows = {
            let mut query = tx.prepare("WITH due AS (SELECT id, phase, json_extract(value, '$.current_outpoint.transactionId') AS transaction_id, json_extract(value, '$.current_outpoint.index') AS output_index, json_extract(value, '$.manifest.query_at') AS query_at, CASE WHEN json_type(value, '$.first_seen.accepted_at_ms')='integer' AND typeof(json_extract(value, '$.first_seen.accepted_at_ms'))='integer' AND json_extract(value, '$.first_seen.accepted_at_ms') >= 0 THEN json_extract(value, '$.first_seen.accepted_at_ms') ELSE 0 END AS first_seen_ms FROM jobs WHERE json_type(value, '$.manifest.query_at')='integer' AND json_extract(value, '$.manifest.query_at') <= ?2) SELECT id, phase, transaction_id, output_index, query_at, first_seen_ms FROM due WHERE first_seen_ms > ?3 OR (first_seen_ms = ?3 AND id > ?1) ORDER BY first_seen_ms, id LIMIT ?4")?;
            let mapped = query.query_map(
                rusqlite::params![after_id, now, after_time, limit as i64],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, u32>(3)?,
                        row.get::<_, u64>(4)?,
                        row.get::<_, u64>(5)?,
                    ))
                },
            )?;
            let mut rows = Vec::new();
            for row in mapped {
                let (id, phase, transaction, index, query_at, first_seen_ms) = row?;
                ensure!(
                    hex32(&id) && hex32(&transaction) && matches!(phase, 0 | 1),
                    "invalid Indexer due projection"
                );
                rows.push(DueJob {
                    id,
                    phase: phase as u8,
                    head: format!("{transaction}:{index}"),
                    query_at,
                    first_seen_ms,
                });
            }
            rows
        };
        let next = if rows.len() == limit {
            rows.last().map(due_cursor)
        } else {
            None
        };
        tx.commit()?;
        Ok(DuePage {
            version,
            rows,
            next,
        })
    }

    /// Reads and validates the full record only if its revision and head still match.
    pub fn read_job(
        &mut self,
        id: &str,
        head: &str,
        expected: &ProjectionVersion,
    ) -> Result<Option<JobRecord>> {
        let tx = self.db.transaction()?;
        let version = projection_version(&tx)?;
        ensure!(
            expected.same_jobs(&version),
            "Indexer jobs changed before record read"
        );
        let row: Option<(i64, String)> = tx
            .query_row("SELECT phase,value FROM jobs WHERE id=?1", [id], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?;
        let record = if let Some((phase, value)) = row {
            ensure!(
                value.len() <= MAX_ROW_BYTES,
                "Indexer job row exceeds capacity"
            );
            let record = JobRecord::parse(id, phase, &value)?;
            let actual = format!(
                "{}:{}",
                record.current_outpoint.transaction_id, record.current_outpoint.index
            );
            if actual == head { Some(record) } else { None }
        } else {
            None
        };
        tx.commit()?;
        Ok(record)
    }

    pub fn snapshot_due(&mut self, now: u64) -> Result<IndexerSnapshot> {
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
        let open_ids = {
            let mut query = tx.prepare("SELECT id FROM jobs ORDER BY id")?;
            let rows = query.query_map([], |row| row.get::<_, String>(0))?;
            let mut ids = std::collections::BTreeSet::new();
            for id in rows {
                ids.insert(id?);
                ensure!(
                    ids.len() <= MAX_JOBS,
                    "Indexer job snapshot exceeds capacity"
                );
            }
            ids
        };
        let jobs = {
            let mut query = tx.prepare(DUE_SQL)?;
            let rows = query.query_map([now], |row| {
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
        Ok(IndexerSnapshot {
            cursor,
            jobs,
            open_ids,
        })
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
                Some("oracle-fifty-atomic/2" | "oracle-fifty-atomic/3" | "oracle-fifty-atomic/4")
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

#[cfg(test)]
mod due_tests {
    use super::*;

    #[test]
    fn due_page_orders_by_first_seen_and_uses_legacy_fallback() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT); CREATE TABLE jobs (id TEXT PRIMARY KEY, phase INTEGER, value TEXT);").unwrap();
        db.execute("INSERT INTO meta VALUES ('cursor', ?1)", ["aa".repeat(32)])
            .unwrap();
        db.execute("INSERT INTO meta VALUES ('jobs_revision', '1')", [])
            .unwrap();
        for (number, first_seen) in [(1, Some(300)), (2, Some(100)), (3, None)] {
            let id = format!("{number:064x}");
            let mut body = serde_json::json!({
                "manifest": {"query_at": 1},
                "current_outpoint": {"transactionId": "bb".repeat(32), "index": number}
            });
            if let Some(first_seen) = first_seen {
                body["first_seen"] = serde_json::json!({"accepted_at_ms": first_seen});
            }
            db.execute(
                "INSERT INTO jobs VALUES (?1, 1, ?2)",
                rusqlite::params![id, body.to_string()],
            )
            .unwrap();
        }
        let mut reader = IndexerReader { db };
        let first = reader.due_page(1, None, 2, None).unwrap();
        assert_eq!(first.rows.len(), 2);
        assert_eq!(first.rows[0].id, format!("{:064x}", 3));
        assert_eq!(first.rows[0].first_seen_ms, 0);
        assert_eq!(first.rows[1].id, format!("{:064x}", 2));
        assert_eq!(first.rows[1].first_seen_ms, 100);
        let second = reader
            .due_page(1, first.next.as_deref(), 2, Some(&first.version))
            .unwrap();
        assert_eq!(second.rows.len(), 1);
        assert_eq!(second.rows[0].id, format!("{:064x}", 1));
        assert_eq!(second.rows[0].first_seen_ms, 300);
    }

    #[test]
    fn due_pages_visit_300_jobs_in_first_seen_order_with_reverse_ids() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT); CREATE TABLE jobs (id TEXT PRIMARY KEY, phase INTEGER, value TEXT);").unwrap();
        db.execute("INSERT INTO meta VALUES ('cursor', ?1)", ["aa".repeat(32)])
            .unwrap();
        db.execute("INSERT INTO meta VALUES ('jobs_revision', '1')", [])
            .unwrap();
        for number in 0..300u64 {
            let id = format!("{number:064x}");
            let body = serde_json::json!({
                "manifest": {"query_at": 1},
                "current_outpoint": {"transactionId": "bb".repeat(32), "index": number},
                "first_seen": {"accepted_at_ms": 300 - number}
            });
            db.execute(
                "INSERT INTO jobs VALUES (?1, 1, ?2)",
                rusqlite::params![id, body.to_string()],
            )
            .unwrap();
        }
        let mut reader = IndexerReader { db };
        let mut after = None;
        let mut version = None;
        let mut ids = Vec::new();
        loop {
            let page = reader
                .due_page(1, after.as_deref(), 17, version.as_ref())
                .unwrap();
            version.get_or_insert(page.version.clone());
            ids.extend(page.rows.iter().map(|row| row.id.clone()));
            after = page.next;
            if after.is_none() {
                break;
            }
        }
        assert_eq!(ids.len(), 300);
        assert_eq!(
            ids,
            (0..300u64)
                .rev()
                .map(|n| format!("{n:064x}"))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn keyset_pages_are_bounded_and_reject_revision_changes() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT); CREATE TABLE jobs (id TEXT PRIMARY KEY, phase INTEGER, value TEXT);").unwrap();
        db.execute("INSERT INTO meta VALUES ('cursor', ?1)", ["aa".repeat(32)])
            .unwrap();
        db.execute("INSERT INTO meta VALUES ('jobs_revision', '1')", [])
            .unwrap();
        for i in 0..300 {
            let id = format!("{i:064x}");
            let body = serde_json::json!({"manifest":{"query_at":1},"current_outpoint":{"transactionId":"bb".repeat(32),"index":i}}).to_string();
            db.execute(
                "INSERT INTO jobs VALUES (?1, ?2, ?3)",
                rusqlite::params![id, i % 2, body],
            )
            .unwrap();
        }
        let mut reader = IndexerReader { db };
        let first = reader.due_page(1, None, 17, None).unwrap();
        assert_eq!(first.rows.len(), 17);
        let mut ids = Vec::new();
        ids.extend(first.rows.iter().map(|row| row.id.clone()));
        let mut after = first.next.clone();
        while let Some(key) = after {
            let page = reader
                .due_page(1, Some(&key), 17, Some(&first.version))
                .unwrap();
            ids.extend(page.rows.iter().map(|row| row.id.clone()));
            after = page.next;
        }
        assert_eq!(ids.len(), 300);
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
        reader
            .db
            .execute("UPDATE meta SET value='2' WHERE key='jobs_revision'", [])
            .unwrap();
        let changed = reader
            .due_page(1, None, 17, Some(&first.version))
            .unwrap_err();
        assert!(changed.is::<IndexerProjectionChanged>());
    }

    #[test]
    fn future_jobs_are_not_passed_to_full_record_parser() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE jobs (id TEXT, phase INTEGER, value TEXT);")
            .unwrap();
        // Both rows are deliberately incomplete job records: only the due row
        // should be selected for full parsing.
        db.execute(
            "INSERT INTO jobs VALUES ('due', 0, ?1)",
            [r#"{"manifest":{"query_at":10}}"#],
        )
        .unwrap();
        db.execute(
            "INSERT INTO jobs VALUES ('future', 0, ?1)",
            [r#"{"manifest":{"query_at":1000}}"#],
        )
        .unwrap();
        let mut query = db.prepare(DUE_SQL).unwrap();
        let ids: Vec<String> = query
            .query_map([10], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(ids, ["due"]);
    }
}
