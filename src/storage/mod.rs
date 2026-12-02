//! Durable compatible SQLite state and immutable transaction outboxes.
//! Network submission must always follow the durable submitted transition.
mod evidence;
mod fifty;
mod fifty_archive;
mod fifty_repair;
mod lineage;
mod observations;
mod outbox;
mod reorg;
mod scan;
mod schema;
use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Duration,
};
pub const MAX_SCAN_HISTORY_ANCHORS: usize = 256;
const MAX_SCAN_HISTORY_BYTES: i64 = 65536;
pub struct Store {
    pub(super) db: Connection,
    pub(super) limits: BTreeMap<String, i64>,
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
        let mut all: BTreeMap<String, i64> = [
            ("max_jobs", 256),
            ("max_fifty_archive_bytes", 16 * 1024 * 1024),
            ("max_reports", 4096),
            ("max_wallet_cells", 2048),
            ("max_report_bytes", 2097152),
            ("max_outbox_bytes", 33554432),
            ("max_discovery_evidence_bytes", 33554432),
            ("max_wallet_bytes", 8388608),
            ("max_db_bytes", 67108864),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v))
        .collect();
        if let Some(l) = limits {
            for (k, v) in l.as_object().context("limits must be an object")? {
                ensure!(all.contains_key(k), "unknown state limit {k}");
                let n = integer(v)?;
                ensure!(n > 0, "invalid state limit");
                all.insert(k.clone(), n);
            }
        }
        ensure!(
            all["max_db_bytes"] >= 65536,
            "database limit must be at least 65536 bytes"
        );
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
        let store = Self { db, limits: all };
        store.set_meta("fifty_storage_limits", &canonical(&json!({"max_jobs":store.limits["max_jobs"],"max_fifty_archive_bytes":store.limits["max_fifty_archive_bytes"],"max_db_bytes":store.limits["max_db_bytes"]}))?)?;
        Ok(store)
    }
    pub(super) fn write<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        if !self.db.is_autocommit() {
            return f();
        }
        self.db.execute_batch("BEGIN IMMEDIATE")?;
        match f() {
            Ok(v) => {
                if let Err(e) = self.db.execute_batch("COMMIT") {
                    let _ = self.db.execute_batch("ROLLBACK");
                    return Err(e.into());
                }
                Ok(v)
            }
            Err(e) => {
                self.db.execute_batch("ROLLBACK")?;
                Err(e)
            }
        }
    }
    pub fn compact(&self) -> Result<()> {
        if self.db.is_autocommit() {
            self.db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); PRAGMA incremental_vacuum(128); PRAGMA wal_checkpoint(TRUNCATE);")?;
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
        let mut count = n(&format!("SELECT count(*) FROM {table}"))?;
        if outbox {
            count += n(&format!("SELECT count(*) FROM {other}"))?;
        }
        ensure!(
            count < self.limits[key],
            "{table} count limit reached; signed state retained"
        );
        if let Some(raw) = raw {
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
    pub fn check_report_capacity(&self) -> Result<()> {
        self.capacity("reports", "max_reports", None, "")
    }
    pub fn save_job(
        &self,
        id: &str,
        manifest: &Value,
        txid: &str,
        anchor: Option<&str>,
    ) -> Result<bool> {
        text(id, "job id")?;
        text(txid, "discovered transaction")?;
        if let Some(a) = anchor {
            text(a, "job anchor")?;
        }
        crate::protocol::validate(manifest)?;
        let raw = canonical(manifest)?;
        self.write(|| {
            let old = self.rows("SELECT * FROM jobs WHERE job_id=?", [id])?;
            if old.is_empty() {
                self.capacity("jobs", "max_jobs", None, "")?;
            }
            let changed = self.db.execute(
                "INSERT OR IGNORE INTO jobs(job_id,manifest,discovered_txid,discovered_anchor,snapshot_cursor) VALUES(?,?,?,?,?)",
                params![id, raw, txid, anchor, anchor],
            )?;
            let row = &self.rows("SELECT * FROM jobs WHERE job_id=?", [id])?[0];
            ensure!(row["manifest"] == raw && row["discovered_txid"] == txid, "conflicting job identity");
            if let Some(anchor) = anchor {
                if row["discovered_anchor"].is_null() {
                    self.db.execute("UPDATE jobs SET discovered_anchor=?,snapshot_cursor=? WHERE job_id=?", params![anchor, anchor, id])?;
                } else {
                    ensure!(row["discovered_anchor"] == anchor, "conflicting job acceptance anchor");
                }
            }
            Ok(changed == 1)
        })
    }
    pub fn jobs(&self) -> Result<Vec<Value>> {
        let mut rows = self.rows("SELECT * FROM jobs ORDER BY job_id", [])?;
        for r in &mut rows {
            for k in ["manifest", "round_snapshots"] {
                r[k] = serde_json::from_str(field(r, k)?)?;
            }
        }
        Ok(rows)
    }
    pub fn get_cursor(&self) -> Result<Option<String>> {
        self.meta("cursor")
    }
    pub fn set_cursor(&self, value: &str) -> Result<()> {
        text(value, "cursor")?;
        self.write(|| self.set_meta("cursor", value))
    }
    pub fn wallet_cells(&self) -> Result<Vec<Value>> {
        self.rows(
            "SELECT cell FROM wallet_cells ORDER BY txid,output_index",
            [],
        )?
        .iter()
        .map(|r| Ok(serde_json::from_str(field(r, "cell")?)?))
        .collect()
    }
    pub(super) fn wallet_usage(&self) -> Result<(i64, i64, i64)> {
        Ok(self.db.query_row(
            "SELECT (SELECT count(*) FROM wallet_cells),(SELECT count(*) FROM wallet_recovery_cells),(SELECT coalesce(sum(length(CAST(cell AS BLOB))),0) FROM wallet_cells)+(SELECT coalesce(sum(length(CAST(cell AS BLOB))),0) FROM wallet_recovery_cells)",
            [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?)
    }
    pub(super) fn apply_wallet_cells(&self, upserts: &[Value], spent: &[Value]) -> Result<usize> {
        for p in spent {
            let (t, i) = point(p)?;
            self.db.execute(
                "DELETE FROM wallet_cells WHERE txid=? AND output_index=?",
                params![t, i],
            )?;
        }
        let mut inserted = 0;
        let (mut live_count, _, mut used_bytes) = self.wallet_usage()?;
        for cell in upserts {
            let (t, i) = point(cell)?;
            let raw = canonical(cell)?;
            ensure!(raw.len() <= 32768, "wallet cell too large");
            let old: Option<String> = self
                .db
                .query_row(
                    "SELECT cell FROM wallet_cells WHERE txid=? AND output_index=?",
                    params![t, i],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(old) = old {
                if old == raw {
                    continue;
                }
                let mut retained: Value = serde_json::from_str(&old)?;
                let recorded_identity = Self::wallet_identity(&retained);
                let incoming_identity = Self::wallet_identity(cell);
                for (index, field) in [
                    "asset",
                    "amount_raw",
                    "utxoEntry.amount",
                    "utxoEntry.scriptPublicKey",
                    "utxoEntry.covenantId",
                    "utxoEntry.isCoinbase",
                ]
                .iter()
                .enumerate()
                {
                    ensure!(
                        recorded_identity[index] == incoming_identity[index],
                        "wallet outpoint identity changed: {}",
                        field
                    );
                }
                // Acceptance DAA is an observation of the current chain view,
                // not part of an immutable transaction output. Preserve every
                // other recorded field, including future proof extensions;
                // contradictory extensions must never be silently overwritten.
                let incoming = cell.as_object().context("wallet cell object required")?;
                let target = retained
                    .as_object_mut()
                    .context("stored wallet cell object required")?;
                for (key, value) in incoming {
                    if key == "utxoEntry" {
                        let entry = value.as_object().context("wallet entry object required")?;
                        let previous = target
                            .get_mut(key)
                            .and_then(Value::as_object_mut)
                            .context("stored wallet entry object required")?;
                        for (field, observation) in entry {
                            if field == "blockDaaScore" {
                                crate::config::uint(observation)?;
                            } else if let Some(recorded) = previous.get(field) {
                                ensure!(
                                    recorded == observation,
                                    "wallet observation metadata changed"
                                );
                            } else {
                                ensure!(!observation.is_null(), "wallet metadata presence changed");
                            }
                            previous.insert(field.clone(), observation.clone());
                        }
                    } else {
                        if let Some(recorded) = target.get(key) {
                            ensure!(recorded == value, "wallet observation metadata changed");
                        } else {
                            ensure!(!value.is_null(), "wallet metadata presence changed");
                        }
                        target.insert(key.clone(), value.clone());
                    }
                }
                let refreshed = canonical(&retained)?;
                if refreshed == old {
                    continue;
                }
                ensure!(refreshed.len() <= 32768, "wallet cell too large");
                used_bytes = used_bytes
                    .checked_sub(old.len() as i64)
                    .and_then(|bytes| bytes.checked_add(refreshed.len() as i64))
                    .context("wallet byte accounting overflow")?;
                ensure!(
                    used_bytes <= self.limits["max_wallet_bytes"],
                    "wallet byte limit reached"
                );
                self.db.execute(
                    "UPDATE wallet_cells SET cell=? WHERE txid=? AND output_index=?",
                    params![refreshed, t, i],
                )?;
                continue;
            }
            ensure!(
                live_count < self.limits["max_wallet_cells"],
                "wallet cell count limit reached"
            );
            used_bytes = used_bytes
                .checked_add(raw.len() as i64)
                .context("wallet byte accounting overflow")?;
            ensure!(
                used_bytes <= self.limits["max_wallet_bytes"],
                "wallet byte limit reached"
            );
            live_count += 1;
            self.db
                .execute("INSERT INTO wallet_cells VALUES(?,?,?)", params![t, i, raw])?;
            inserted += 1;
        }
        Ok(inserted)
    }
    pub fn import_wallet_cells(&self, cells: &[Value]) -> Result<usize> {
        self.write(|| self.apply_wallet_cells(cells, &[]))
    }
}
