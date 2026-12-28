//! Durable projection of job availability at the accepted-chain cursor.
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use std::{path::Path, time::Duration};

const RETAIN_ANCHORS: i64 = 4096;

/// A protocol transition for one job. Updates within an anchor retain their order.
#[derive(Debug, Clone)]
pub enum JobUpdate {
    /// `value` is a private phase-0 or phase-1 recognition record.
    Upsert { id: String, value: Value },
    /// Phase 2, 3 or 4, or an otherwise unavailable job.
    Remove { id: String },
}

pub struct Store {
    db: Connection,
}

fn validate_hash(hash: &str) -> Result<()> {
    ensure!(
        hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid chain hash"
    );
    Ok(())
}

fn validate_id(id: &str) -> Result<()> {
    ensure!(!id.is_empty() && id.len() <= 256, "invalid job id");
    Ok(())
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        Self::from_connection(Connection::open(path)?)
    }

    pub fn open_memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory()?)
    }

    fn from_connection(db: Connection) -> Result<Self> {
        db.busy_timeout(Duration::from_secs(5))?;
        // SQLite only applies this setting to an empty database without a
        // VACUUM. Never rebuild a live legacy database during normal startup.
        let empty: bool =
            db.query_row("SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| {
                r.get(0)
            })?;
        if empty {
            db.execute_batch("PRAGMA auto_vacuum=INCREMENTAL;")?;
        }
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             PRAGMA wal_autocheckpoint=256;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS meta (
                 key TEXT PRIMARY KEY, value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS jobs (
                 id TEXT PRIMARY KEY, phase INTEGER NOT NULL CHECK(phase IN (0,1)),
                 value TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS jobs_phase ON jobs(phase,id);
             CREATE TABLE IF NOT EXISTS anchors (
                 seq INTEGER PRIMARY KEY AUTOINCREMENT,
                 hash TEXT UNIQUE NOT NULL, parent TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS receipt_closures (
                 anchor TEXT NOT NULL REFERENCES anchors(hash) ON DELETE CASCADE,
                 id TEXT NOT NULL, phase INTEGER NOT NULL CHECK(phase IN (2,4)),
                 value TEXT NOT NULL, PRIMARY KEY(id,phase)
             );
             CREATE TABLE IF NOT EXISTS undo (
                 anchor TEXT NOT NULL, id TEXT NOT NULL, prior_phase INTEGER,
                 prior_value TEXT, PRIMARY KEY(anchor,id),
                 FOREIGN KEY(anchor) REFERENCES anchors(hash) ON DELETE CASCADE
             );",
        )?;
        let version: Option<String> = db
            .query_row(
                "SELECT value FROM meta WHERE key='schema_version'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        match version.as_deref() {
            Some("1") => {}
            None => {
                db.execute("INSERT INTO meta VALUES('schema_version','1')", [])?;
            }
            Some(_) => anyhow::bail!("unsupported indexer database schema"),
        }
        db.execute("INSERT OR IGNORE INTO meta VALUES('jobs_revision','0')", [])?;
        Ok(Self { db })
    }

    /// Rebuild a legacy database explicitly while the indexer writer is stopped.
    /// This preserves the cursor, live jobs, and bounded undo journal.
    pub fn compact_offline(&mut self) -> Result<()> {
        self.checkpoint_truncate()?;
        let mode: i64 = self.db.query_row("PRAGMA auto_vacuum", [], |r| r.get(0))?;
        if mode != 2 {
            self.db
                .execute_batch("PRAGMA auto_vacuum=INCREMENTAL; VACUUM;")?;
        }
        self.db.execute_batch("PRAGMA incremental_vacuum")?;
        self.checkpoint_truncate()?;
        Ok(())
    }

    fn checkpoint_truncate(&self) -> Result<()> {
        let busy: i64 = self
            .db
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
        ensure!(
            busy == 0,
            "WAL checkpoint is busy; stop other database users"
        );
        Ok(())
    }

    pub fn cursor(&self) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT value FROM meta WHERE key='cursor'", [], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn jobs_revision(&self) -> Result<u64> {
        let value: String = self.db.query_row(
            "SELECT value FROM meta WHERE key='jobs_revision'",
            [],
            |r| r.get(0),
        )?;
        Ok(value.parse()?)
    }

    /// Capture the current selected tip once. Historical jobs are never imported.
    pub fn initialize(&mut self, tip: &str) -> Result<()> {
        validate_hash(tip)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("INSERT OR IGNORE INTO meta VALUES('cursor',?)", [tip])?;
        tx.execute("INSERT OR IGNORE INTO meta VALUES('start_anchor',?)", [tip])?;
        tx.commit()?;
        Ok(())
    }

    /// Private recognition state; phase 0 must survive until activation.
    pub fn tracked_jobs(&self) -> Result<Vec<Value>> {
        self.read_jobs(None)
    }

    /// Publicly available phase-1 jobs, with recognizer-only fields omitted.
    pub fn current_jobs(&self) -> Result<Vec<Value>> {
        self.read_jobs(Some(1))?
            .into_iter()
            .map(|mut value| {
                let object = value
                    .as_object_mut()
                    .context("stored job is not an object")?;
                object.retain(|key, _| !key.starts_with('_'));
                Ok(value)
            })
            .collect()
    }

    fn read_jobs(&self, phase: Option<i64>) -> Result<Vec<Value>> {
        let sql = if phase.is_some() {
            "SELECT value FROM jobs WHERE phase=1 ORDER BY id"
        } else {
            "SELECT value FROM jobs ORDER BY id"
        };
        let mut stmt = self.db.prepare(sql)?;
        stmt.query_map([], |row| row.get::<_, String>(0))?
            .map(|row| Ok(serde_json::from_str(&row?)?))
            .collect()
    }

    /// Apply one accepted anchor, including empty anchors, atomically with the cursor.
    pub fn apply_anchor(&mut self, anchor: &str, updates: &[JobUpdate]) -> Result<()> {
        self.apply_with_closures(anchor, updates, &[])
    }

    pub(crate) fn full_jobs(&self) -> Result<Vec<Value>> {
        let mut stmt=self.db.prepare("SELECT value FROM receipt_closures a WHERE phase=2 AND NOT EXISTS(SELECT 1 FROM receipt_closures b WHERE b.id=a.id AND b.phase=4)")?;
        stmt.query_map([], |r| r.get::<_, String>(0))?
            .map(|s| Ok(serde_json::from_str(&s?)?))
            .collect()
    }

    pub(crate) fn apply_with_closures(
        &mut self,
        anchor: &str,
        updates: &[JobUpdate],
        closures: &[(String, u8, Value)],
    ) -> Result<()> {
        validate_hash(anchor)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let parent: String = tx
            .query_row("SELECT value FROM meta WHERE key='cursor'", [], |r| {
                r.get(0)
            })
            .context("indexer has no startup baseline")?;
        ensure!(anchor != parent, "anchor cannot be its own parent");
        tx.execute(
            "INSERT INTO anchors(hash,parent) VALUES(?,?)",
            params![anchor, parent],
        )?;
        for (id, phase, value) in closures {
            validate_id(id)?;
            let raw = serde_json::to_string(value)?;
            ensure!(raw.len() <= 4 * 1024 * 1024, "oversized job closure");
            tx.execute(
                "INSERT INTO receipt_closures(anchor,id,phase,value) VALUES(?,?,?,?)",
                params![anchor, id, phase, raw],
            )?;
        }
        let mut original = std::collections::BTreeMap::new();
        for update in updates {
            let id = match update {
                JobUpdate::Upsert { id, .. } | JobUpdate::Remove { id } => id,
            };
            validate_id(id)?;
            let prior: Option<(i64, String)> = tx
                .query_row("SELECT phase,value FROM jobs WHERE id=?", [id], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .optional()?;
            original.entry(id.clone()).or_insert_with(|| prior.clone());
            tx.execute(
                "INSERT OR IGNORE INTO undo(anchor,id,prior_phase,prior_value) VALUES(?,?,?,?)",
                params![
                    anchor,
                    id,
                    prior.as_ref().map(|v| v.0),
                    prior.as_ref().map(|v| &v.1)
                ],
            )?;
            match update {
                JobUpdate::Upsert { value, .. } => {
                    let phase = value
                        .get("phase")
                        .and_then(Value::as_i64)
                        .context("job projection needs numeric phase")?;
                    ensure!(
                        matches!(phase, 0 | 1) && value.is_object(),
                        "only phase-0 and phase-1 jobs may be stored"
                    );
                    if let Some(record_id) = value.get("job_id").and_then(Value::as_str) {
                        ensure!(record_id == id, "job projection id differs from update id");
                    }
                    tx.execute(
                        "INSERT INTO jobs(id,phase,value) VALUES(?,?,?) ON CONFLICT(id) DO UPDATE SET phase=excluded.phase,value=excluded.value",
                        params![id, phase, serde_json::to_string(value)?],
                    )?;
                }
                JobUpdate::Remove { .. } => {
                    tx.execute("DELETE FROM jobs WHERE id=?", [id])?;
                }
            }
        }
        let mut changed = false;
        for (id, prior) in original {
            let current: Option<(i64, String)> = tx
                .query_row("SELECT phase,value FROM jobs WHERE id=?", [&id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?;
            changed |= current != prior;
        }
        if changed {
            bump_revision(&tx)?;
        }
        tx.execute("UPDATE meta SET value=? WHERE key='cursor'", [anchor])?;
        tx.execute(
            "DELETE FROM anchors WHERE hash IN (
                SELECT hash FROM anchors ORDER BY seq DESC LIMIT -1 OFFSET ?
             )",
            [RETAIN_ANCHORS],
        )?;
        let seq: i64 = tx.query_row("SELECT seq FROM anchors WHERE hash=?", [anchor], |r| {
            r.get(0)
        })?;
        tx.commit()?;
        // Maintenance is deliberately outside the cursor transaction: a
        // filesystem error must not turn a committed anchor into a retry.
        if seq % 64 == 0 {
            let result = (|| -> Result<()> {
                let mode: i64 = self.db.query_row("PRAGMA auto_vacuum", [], |r| r.get(0))?;
                if mode == 2 {
                    self.db.execute_batch("PRAGMA incremental_vacuum(256)")?;
                }
                Ok(())
            })();
            if let Err(error) = result {
                eprintln!("indexer storage maintenance failed: {error:#}");
            }
        }
        Ok(())
    }

    /// Reverse a verified tip-first suffix. The caller supplies the source's ancestor.
    pub fn rewind(&mut self, removed: &[String], ancestor: &str) -> Result<()> {
        validate_hash(ancestor)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut cursor: String = tx
            .query_row("SELECT value FROM meta WHERE key='cursor'", [], |r| {
                r.get(0)
            })
            .context("indexer has no startup baseline")?;
        let baseline: String =
            tx.query_row("SELECT value FROM meta WHERE key='start_anchor'", [], |r| {
                r.get(0)
            })?;
        ensure!(
            removed.len() <= RETAIN_ANCHORS as usize,
            "reorg exceeds retained history"
        );
        // Verify the whole suffix before changing any projection row.
        let mut removed_baseline = false;
        for (position, hash) in removed.iter().enumerate() {
            validate_hash(hash)?;
            ensure!(*hash == cursor, "reorg suffix does not match saved cursor");
            let parent: Option<String> = tx
                .query_row("SELECT parent FROM anchors WHERE hash=?", [hash], |r| {
                    r.get(0)
                })
                .optional()?;
            if let Some(parent) = parent {
                cursor = parent;
            } else {
                ensure!(
                    position + 1 == removed.len() && *hash == baseline,
                    "reorg exceeds retained history; manual recovery required"
                );
                // The initial tip was observed but never scanned into the journal.
                removed_baseline = true;
                cursor = ancestor.to_owned();
            }
        }
        ensure!(cursor == ancestor, "reorg ancestor does not match journal");
        let mut original = std::collections::BTreeMap::new();
        for hash in removed {
            if removed_baseline && *hash == baseline {
                continue;
            }
            let mut stmt =
                tx.prepare("SELECT id,prior_phase,prior_value FROM undo WHERE anchor=?")?;
            let rows = stmt
                .query_map([hash], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<i64>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            drop(stmt);
            for (id, phase, value) in rows {
                if !original.contains_key(&id) {
                    let current: Option<(i64, String)> = tx
                        .query_row("SELECT phase,value FROM jobs WHERE id=?", [&id], |r| {
                            Ok((r.get(0)?, r.get(1)?))
                        })
                        .optional()?;
                    original.insert(id.clone(), current);
                }
                match (phase, value) {
                    (Some(phase), Some(value)) => {
                        tx.execute("INSERT INTO jobs(id,phase,value) VALUES(?,?,?) ON CONFLICT(id) DO UPDATE SET phase=excluded.phase,value=excluded.value",
                            params![id,phase,value])?;
                    }
                    (None, None) => {
                        tx.execute("DELETE FROM jobs WHERE id=?", [id])?;
                    }
                    _ => anyhow::bail!("corrupt reorg journal"),
                }
            }
            tx.execute("DELETE FROM anchors WHERE hash=?", [hash])?;
        }
        let mut changed = false;
        for (id, prior) in original {
            let current: Option<(i64, String)> = tx
                .query_row("SELECT phase,value FROM jobs WHERE id=?", [&id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .optional()?;
            changed |= current != prior;
        }
        if changed {
            bump_revision(&tx)?;
        }
        tx.execute("UPDATE meta SET value=? WHERE key='cursor'", [ancestor])?;
        if removed_baseline {
            tx.execute(
                "UPDATE meta SET value=? WHERE key='start_anchor'",
                [ancestor],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}

fn bump_revision(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    let value: String = tx.query_row(
        "SELECT value FROM meta WHERE key='jobs_revision'",
        [],
        |r| r.get(0),
    )?;
    let next = value
        .parse::<u64>()?
        .checked_add(1)
        .context("jobs revision overflow")?;
    tx.execute(
        "UPDATE meta SET value=? WHERE key='jobs_revision'",
        [next.to_string()],
    )?;
    Ok(())
}

#[cfg(test)]
mod reclaim_tests {
    use super::*;
    #[test]
    fn reclaim_closure_follows_anchor_rollback() -> Result<()> {
        let mut store = Store::open_memory()?;
        let (a, b, c) = ("11".repeat(32), "22".repeat(32), "33".repeat(32));
        store.initialize(&a)?;
        let v = serde_json::json!({"id":"job"});
        store.apply_with_closures(&b, &[], &[("job".into(), 2, v.clone())])?;
        assert_eq!(store.full_jobs()?, vec![v.clone()]);
        assert!(store.current_jobs()?.is_empty());
        store.apply_with_closures(&c, &[], &[("job".into(), 4, v.clone())])?;
        assert!(store.full_jobs()?.is_empty());
        store.rewind(&[c], &b)?;
        assert_eq!(store.full_jobs()?, vec![v]);
        store.rewind(&[b], &a)?;
        assert!(store.full_jobs()?.is_empty());
        Ok(())
    }
}
