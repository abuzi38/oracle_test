//! Durable compatible SQLite state and immutable transaction outboxes.
//! Network submission must always follow the durable submitted transition.
mod ancestry;
mod ancestry_provenance;
mod evidence;
mod fifty;
mod fifty_archive;
mod fifty_repair;
mod fifty_submission;
mod jobs;
mod limits;
mod lineage;
mod observations;
mod outbox;
mod pending_page;
mod prune;
mod rejections;
mod reorg;
mod retirement;
mod scan;
mod scan_confirmations;
mod scheduling;
mod schema;
mod submission_job;
mod transaction;
mod wallet;
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Duration,
};
pub const MAX_SCAN_HISTORY_ANCHORS: usize = 256;
const MAX_SCAN_HISTORY_BYTES: i64 = 65536;
pub struct Store {
    pub(super) db: Connection,
    pub(super) limits: BTreeMap<String, i64>,
    poisoned: Cell<bool>,
}
pub fn canonical(v: &Value) -> Result<String> {
    Ok(String::from_utf8(crate::protocol::canonical(v)?)?)
}
pub fn due_rounds(manifest: &Value, now: i64) -> Result<Vec<i64>> {
    let t = &manifest["time"];
    let start = integer(&t["start"])?;
    let end = integer(&t["end"])?;
    let step = integer(&t["step"])?;
    ensure!(step > 0 && end > start, "invalid schedule");
    let window = t["window"].as_i64().unwrap_or(step.min(60));
    let latest = (now - start).div_euclid(step).min((end - start - 1) / step);
    let earliest = 0.max((now - window - start).div_euclid(step) + 1);
    Ok((earliest..=latest).collect())
}
fn integer(v: &Value) -> Result<i64> {
    v.as_i64().context("expected integer")
}
fn text<'a>(v: &'a str, name: &str) -> Result<&'a str> {
    ensure!(
        !v.is_empty() && v.len() <= 256,
        "{name} must be a nonempty bounded string"
    );
    Ok(v)
}
fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .with_context(|| format!("missing string {key}"))
}
fn point(v: &Value) -> Result<(String, i64)> {
    let p = if v.get("outpoint").is_some() {
        &v["outpoint"]
    } else {
        v
    };
    let tx = if let Some(parts) = p.as_array() {
        ensure!(parts.len() == 2, "invalid outpoint tuple");
        parts[0].as_str()
    } else {
        p["transactionId"].as_str().or_else(|| p["txid"].as_str())
    }
    .context("missing outpoint transaction id")?;
    text(tx, "outpoint transaction id")?;
    let index = if let Some(parts) = p.as_array() {
        integer(&parts[1])?
    } else {
        integer(&p["index"])?
    };
    ensure!(
        (0..=u32::MAX as i64).contains(&index),
        "invalid output index"
    );
    Ok((tx.into(), index))
}
impl Store {
    /// Inspect durable state without initializing schema or changing journal mode.
    /// SQLite may require WAL shared-memory sidecars when reading a live WAL database.
    pub fn read_status(path: &Path) -> Result<Value> {
        let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(Duration::from_secs(10))?;
        let mut counts = json!({});
        for table in [
            "jobs",
            "fifty_heads",
            "reports",
            "wallet_cells",
            "wallet_transactions",
        ] {
            counts[if table == "fifty_heads" {
                "fifty_jobs"
            } else {
                table
            }] = json!(
                db.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row
                    .get::<_, i64>(0))?
            );
        }
        let cursor: Option<String> = db
            .query_row("SELECT value FROM metadata WHERE key='cursor'", [], |row| {
                row.get(0)
            })
            .optional()?;
        // Public delivery counters only: never expose observations, signed
        // payloads, credentials or wallet material from a status inspection.
        let mut delivery = json!({});
        for table in [
            "reports",
            "wallet_transactions",
            "wallet_deliveries",
            "reward_claims",
            "collected_rounds",
        ] {
            let exists: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
                [table],
                |row| row.get(0),
            )?;
            if !exists {
                continue;
            }
            if table == "collected_rounds" {
                counts[if table == "fifty_heads" {
                    "fifty_jobs"
                } else {
                    table
                }] = json!(
                    db.query_row("SELECT count(*) FROM collected_rounds", [], |row| row
                        .get::<_, i64>(0))?
                );
                continue;
            }
            let mut states = json!({});
            let mut statement = db.prepare(&format!(
                "SELECT status,count(*) FROM {table} GROUP BY status"
            ))?;
            for row in statement.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })? {
                let (status, count) = row?;
                states[status] = json!(count);
            }
            delivery[table] = states;
        }
        Ok(
            json!({"counts": counts, "cursor": cursor, "delivery": delivery,"fifty_storage":fifty_archive::usage(&db)?}),
        )
    }
    pub fn open(path: &Path, limits: Option<Value>) -> Result<Self> {
        let all = limits::parse(limits)?;
        if path != Path::new(":memory:")
            && let Some(p) = path.parent().filter(|p| !p.as_os_str().is_empty())
        {
            std::fs::create_dir_all(p)?;
        }
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(10))?;
        let application: i64 = db.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        let populated: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%')", [], |r| r.get(0))?;
        ensure!(
            application == 0x4f524134 || application == 0 && !populated,
            "compatible_node_database_required_keep_existing_history"
        );
        db.execute_batch("PRAGMA application_id=1330790708")?;
        db.execute_batch("PRAGMA foreign_keys=ON")?;
        let size: i64 = db.query_row("PRAGMA page_size", [], |r| r.get(0))?;
        let count: i64 = db.query_row("PRAGMA page_count", [], |r| r.get(0))?;
        ensure!(
            count * size <= all["max_db_bytes"],
            "existing database exceeds configured byte limit"
        );
        let vacuum: i64 = db.query_row("PRAGMA auto_vacuum", [], |r| r.get(0))?;
        if vacuum != 2 {
            db.execute_batch("PRAGMA auto_vacuum=INCREMENTAL; VACUUM;")?;
        }
        let size: i64 = db.query_row("PRAGMA page_size", [], |r| r.get(0))?;
        let max: i64 = db.query_row(
            &format!("PRAGMA max_page_count={}", all["max_db_bytes"] / size),
            [],
            |r| r.get(0),
        )?;
        ensure!(
            max * size <= all["max_db_bytes"],
            "existing database exceeds configured byte limit"
        );
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=64; PRAGMA journal_size_limit=1048576; PRAGMA synchronous=FULL;")?;
        schema::initialize(&db)?;
        let store = Self {
            db,
            limits: all,
            poisoned: Cell::new(false),
        };
        store.write(|| store.remove_legacy_closed_jobs())?;
        store.set_meta(
            "fifty_storage_limits",
            &canonical(&json!({
                "max_jobs": limits::public(store.limits["max_jobs"]),
                "max_fifty_archive_bytes": limits::public(store.limits["max_fifty_archive_bytes"]),
                "max_db_bytes": limits::public(store.limits["max_db_bytes"]),
            }))?,
        )?;
        Ok(store)
    }
    pub fn compact(&self) -> Result<()> {
        ensure!(
            !self.poisoned.get(),
            "database rollback failed; reopen required"
        );
        if self.db.is_autocommit() {
            // Background housekeeping must not wait for an unrelated WAL reader.
            self.db.execute_batch("PRAGMA wal_checkpoint(PASSIVE); PRAGMA incremental_vacuum(128); PRAGMA wal_checkpoint(PASSIVE);")?;
        }
        Ok(())
    }
    pub fn close(self) -> Result<()> {
        self.compact()?;
        self.db.close().map_err(|(_, e)| e.into())
    }
    pub(super) fn rows(&self, sql: &str, args: impl rusqlite::Params) -> Result<Vec<Value>> {
        let mut s = self.db.prepare_cached(sql)?;
        let names = s
            .column_names()
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let mut r = s.query(args)?;
        let mut result = Vec::new();
        while let Some(row) = r.next()? {
            let mut obj = serde_json::Map::new();
            for (i, n) in names.iter().enumerate() {
                use rusqlite::types::ValueRef;
                let v = match row.get_ref(i)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(v) => json!(v),
                    ValueRef::Real(v) => json!(v),
                    ValueRef::Text(v) => json!(std::str::from_utf8(v)?),
                    ValueRef::Blob(v) => json!(hex::encode(v)),
                };
                obj.insert(n.clone(), v);
            }
            result.push(Value::Object(obj));
        }
        Ok(result)
    }
    pub(super) fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT value FROM metadata WHERE key=?", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }
    pub(super) fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO metadata VALUES (?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value WHERE metadata.value<>excluded.value",
            params![key, value],
        )?;
        Ok(())
    }
    pub fn counts(&self) -> Result<Value> {
        let mut v = json!({});
        for t in [
            "jobs",
            "fifty_heads",
            "reports",
            "wallet_cells",
            "wallet_transactions",
        ] {
            v[if t == "fifty_heads" { "fifty_jobs" } else { t }] = json!(self.db.query_row(
                &format!("SELECT count(*) FROM {t}"),
                [],
                |r| r.get::<_, i64>(0)
            )?);
        }
        Ok(v)
    }
    pub(super) fn capacity(
        &self,
        table: &str,
        key: &str,
        raw: Option<&str>,
        byte_key: &str,
    ) -> Result<()> {
        let n = |sql: &str| -> Result<i64> { Ok(self.db.query_row(sql, [], |r| r.get(0))?) };
        let outbox = table == "reports" || table == "wallet_transactions";
        let other = if table == "reports" {
            "wallet_transactions"
        } else {
            "reports"
        };
        if self.limits[key] != i64::MAX {
            let mut count = n(&format!("SELECT count(*) FROM {table}"))?;
            if outbox {
                count += n(&format!("SELECT count(*) FROM {other}"))?;
            }
            ensure!(
                count < self.limits[key],
                "{table} count limit reached; signed state retained"
            );
        }
        if let Some(raw) = raw.filter(|_| self.limits[byte_key] != i64::MAX) {
            let col = if outbox { "payload" } else { "cell" };
            let mut used = n(&format!(
                "SELECT coalesce(sum(length(CAST({col} AS BLOB))),0) FROM {table}"
            ))?;
            if outbox {
                used += n(&format!(
                    "SELECT coalesce(sum(length(CAST(payload AS BLOB))),0) FROM {other}"
                ))?;
                used += self
                    .meta("outbox_confirmation_anchors")?
                    .map_or(0, |s| s.len() as i64);
            }
            if table == "wallet_cells" || table == "wallet_recovery_cells" {
                let sibling = if table == "wallet_cells" {
                    "wallet_recovery_cells"
                } else {
                    "wallet_cells"
                };
                used += n(&format!(
                    "SELECT coalesce(sum(length(CAST(cell AS BLOB))),0) FROM {sibling}"
                ))?;
            }
            ensure!(
                used + raw.len() as i64 <= self.limits[byte_key],
                "{table} byte limit reached; signed state retained"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod scaling_tests;

#[cfg(test)]
mod reliability_tests;

#[cfg(test)]
mod idle_tests;

#[cfg(test)]
mod ancestry_tests;
