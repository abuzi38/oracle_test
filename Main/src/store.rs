//! Durable frozen answers and one-shot financial intents. No private key lives here.
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeSet, path::Path, time::Duration};

const REWARD_SOMPI: u64 = 200_000_000;
type StoredIntentIdentity = (String, String, String, String, String, String, Option<u64>);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrozenObservation {
    pub job_id: String,
    pub node_key: String,
    pub manifest_hash: String,
    pub query_at: u64,
    pub collected_at: u64,
    pub selected_source_index: usize,
    pub selected_value: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PreparedIntent {
    pub txid: String,
    pub job_id: String,
    pub operation: String,
    pub head_outpoint: String,
    pub pre_submit_anchor: String,
    pub node_key: String,
    pub admission_previous_pool_sompi: Option<u64>,
    pub unsigned_transaction: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PendingIntent {
    pub intent: PreparedIntent,
    pub status: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConfirmedIntent {
    pub intent: PreparedIntent,
    pub proof: AcceptedProof,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcceptedProof {
    pub accepting_block: String,
    pub acceptance_daa_score: u64,
    pub reward_sompi: u64,
}

pub struct Store {
    db: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             PRAGMA foreign_keys=ON;
             CREATE TABLE IF NOT EXISTS observations (
                 job_id TEXT NOT NULL, node_key TEXT NOT NULL,
                 manifest_hash TEXT NOT NULL, query_at INTEGER NOT NULL,
                 collected_at INTEGER NOT NULL, source_index INTEGER NOT NULL,
                 selected_value TEXT NOT NULL, missing_since_daa INTEGER,
                 PRIMARY KEY(job_id,node_key)
             );
             CREATE TABLE IF NOT EXISTS intents (
                 txid TEXT PRIMARY KEY, job_id TEXT NOT NULL,
                 operation TEXT NOT NULL, head_outpoint TEXT NOT NULL,
                 pre_submit_anchor TEXT NOT NULL,
                 node_key TEXT NOT NULL, admission_previous_pool_sompi INTEGER,
                 unsigned_json TEXT NOT NULL,
                 status TEXT NOT NULL CHECK(status IN ('prepared','send_started','confirmed')),
                 accepting_block TEXT, acceptance_daa INTEGER, reward_sompi INTEGER
             );
             CREATE INDEX IF NOT EXISTS intents_accepting_block ON intents(accepting_block);
             CREATE INDEX IF NOT EXISTS intents_status_txid ON intents(status,txid);
             CREATE TABLE IF NOT EXISTS reservations (
                 outpoint TEXT PRIMARY KEY, txid TEXT NOT NULL REFERENCES intents(txid) ON DELETE CASCADE
             );
             CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT OR IGNORE INTO meta(key,value) VALUES('schema_version','2');
             INSERT OR IGNORE INTO meta(key,value) VALUES('earned_compacted_sompi','0');",
        )?;
        let version: String = db.query_row(
            "SELECT value FROM meta WHERE key='schema_version'",
            [],
            |row| row.get(0),
        )?;
        ensure!(version == "2", "unsupported Main journal schema");
        Ok(Self { db })
    }

    pub fn freeze(
        &mut self,
        job_id: &str,
        node_key: &str,
        observation: &Value,
    ) -> Result<FrozenObservation> {
        ensure!(
            !job_id.is_empty() && !node_key.is_empty(),
            "job or node identity missing"
        );
        let hash = observation["manifest_hash"]
            .as_str()
            .context("manifest hash missing")?;
        ensure!(
            hash.len() == 64 && hex::decode(hash)?.len() == 32,
            "manifest hash width"
        );
        let query_at = observation["query_at"]
            .as_u64()
            .context("query time missing")?;
        let collected_at = observation["collected_at"]
            .as_u64()
            .context("collection time missing")?;
        ensure!(collected_at >= query_at, "observation precedes query time");
        let source_index = observation["selected_source_index"]
            .as_u64()
            .context("source index missing")?;
        ensure!(source_index < 3, "source index out of range");
        let value = observation["selected_value"]
            .as_str()
            .context("selected value missing")?;
        oracle_node::fifty::parse_decimal(value)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR IGNORE INTO observations(job_id,node_key,manifest_hash,query_at,collected_at,source_index,selected_value) VALUES(?,?,?,?,?,?,?)",
            params![
                job_id,
                node_key,
                hash,
                query_at,
                collected_at,
                source_index,
                value
            ],
        )?;
        let frozen = read_frozen(&tx, job_id, node_key)?.context("frozen answer missing")?;
        ensure!(
            frozen.manifest_hash == hash && frozen.query_at == query_at,
            "frozen answer manifest differs"
        );
        tx.commit()?;
        Ok(frozen)
    }

    pub fn frozen(&self, job_id: &str, node_key: &str) -> Result<Option<FrozenObservation>> {
        read_frozen(&self.db, job_id, node_key)
    }

    /// False means another exact intent owns at least one requested input.
    pub fn reserve_intent(&mut self, intent: &PreparedIntent, inputs: &[String]) -> Result<bool> {
        ensure!(
            !intent.txid.is_empty() && !intent.job_id.is_empty(),
            "intent identity missing"
        );
        ensure!(
            matches!(intent.operation.as_str(), "activate" | "receipt" | "admit"),
            "unsupported intent operation"
        );
        ensure!(
            intent.unsigned_transaction.is_object(),
            "unsigned transaction must be an object"
        );
        ensure!(
            intent.pre_submit_anchor.len() == 64
                && hex::decode(&intent.pre_submit_anchor)?.len() == 32,
            "pre-submit anchor must be a block hash"
        );
        ensure!(
            intent.node_key.len() == 64 && hex::decode(&intent.node_key)?.len() == 32,
            "intent node key must be 32 bytes"
        );
        ensure!(
            intent.admission_previous_pool_sompi.is_some() == (intent.operation == "admit"),
            "admission previous pool required only for admission"
        );
        ensure!(!inputs.is_empty(), "intent has no inputs");
        let json = serde_json::to_string(&intent.unsigned_transaction)?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing: Option<StoredIntentIdentity> = tx
            .query_row(
                "SELECT job_id,operation,head_outpoint,pre_submit_anchor,unsigned_json,node_key,admission_previous_pool_sompi FROM intents WHERE txid=?",
                [intent.txid.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?,row.get(5)?,row.get(6)?)),
            )
            .optional()?;
        if let Some((job, operation, head, anchor, payload, node_key, previous_pool)) = existing {
            ensure!(
                job == intent.job_id
                    && operation == intent.operation
                    && head == intent.head_outpoint
                    && anchor == intent.pre_submit_anchor
                    && payload == json
                    && node_key == intent.node_key
                    && previous_pool == intent.admission_previous_pool_sompi,
                "same transaction ID has different immutable intent"
            );
            let mut statement =
                tx.prepare("SELECT outpoint FROM reservations WHERE txid=? ORDER BY outpoint")?;
            let saved: Vec<String> = statement
                .query_map([intent.txid.as_str()], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let mut requested = inputs.to_vec();
            requested.sort();
            requested.dedup();
            ensure!(
                saved == requested,
                "same intent has different input reservations"
            );
            return Ok(true);
        }
        let mut unique = inputs.to_vec();
        unique.sort();
        unique.dedup();
        ensure!(unique.len() == inputs.len(), "duplicate input reservation");
        for outpoint in &unique {
            ensure!(!outpoint.is_empty(), "empty input outpoint");
            let owner: Option<String> = tx
                .query_row(
                    "SELECT txid FROM reservations WHERE outpoint=?",
                    [outpoint],
                    |row| row.get(0),
                )
                .optional()?;
            if owner.is_some() {
                return Ok(false);
            }
        }
        tx.execute(
            "INSERT INTO intents(txid,job_id,operation,head_outpoint,pre_submit_anchor,unsigned_json,node_key,admission_previous_pool_sompi,status)
            VALUES(?,?,?,?,?,?,?,?,'prepared')",
            params![
                intent.txid,
                intent.job_id,
                intent.operation,
                intent.head_outpoint,
                intent.pre_submit_anchor,
                json,
                intent.node_key,
                intent.admission_previous_pool_sompi,
            ],
        )?;
        for outpoint in unique {
            tx.execute(
                "INSERT INTO reservations(outpoint,txid) VALUES(?,?)",
                params![outpoint, intent.txid],
            )?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// This transition is the last durable step before one Signer call. It cannot be repeated.
    pub fn mark_send_started(&mut self, txid: &str) -> Result<()> {
        let changed = self.db.execute(
            "UPDATE intents SET status='send_started' WHERE txid=? AND status='prepared'",
            [txid],
        )?;
        ensure!(changed == 1, "intent already sent or missing");
        Ok(())
    }

    /// Only a never-sent intent may release its input reservations.
    pub fn cancel_prepared(&mut self, txid: &str) -> Result<()> {
        let changed = self.db.execute(
            "DELETE FROM intents WHERE txid=? AND status='prepared'",
            [txid],
        )?;
        ensure!(changed == 1, "intent is not safely cancellable");
        Ok(())
    }

    pub fn confirm(&mut self, txid: &str, proof: &AcceptedProof) -> Result<()> {
        ensure!(
            !proof.accepting_block.is_empty() && proof.acceptance_daa_score > 0,
            "accepted proof incomplete"
        );
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (operation, unsigned_json, node_key, previous_pool): (String,String,String,Option<u64>) = tx
            .query_row(
                "SELECT operation,unsigned_json,node_key,admission_previous_pool_sompi FROM intents WHERE txid=? AND status='send_started'",
                [txid],
                |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
            )
            .context("intent not awaiting confirmation")?;
        if operation == "admit" {
            let unsigned: Value = serde_json::from_str(&unsigned_json)?;
            let previous = previous_pool.context("admission previous pool missing")?;
            let next_raw = unsigned["outputs"][2]["amount"]
                .as_str()
                .context("admission next pool missing")?;
            let next = next_raw.parse::<u64>()?;
            ensure!(next.to_string() == next_raw, "noncanonical admission pool");
            crate::worker::validate_admission_reward(&unsigned, &node_key, previous, next)?;
        }
        let expected = if operation == "admit" {
            REWARD_SOMPI
        } else {
            0
        };
        ensure!(
            proof.reward_sompi == expected,
            "accepted reward differs from operation"
        );
        tx.execute("UPDATE intents SET status='confirmed',accepting_block=?,acceptance_daa=?,reward_sompi=? WHERE txid=?",
            params![proof.accepting_block,proof.acceptance_daa_score,proof.reward_sompi,txid])?;
        tx.commit()?;
        Ok(())
    }

    /// Called only after external proof that the named accepting block was orphaned.
    pub fn rollback_confirmation(&mut self, txid: &str, orphan_anchor: &str) -> Result<()> {
        let changed = self.db.execute("UPDATE intents SET status='send_started',accepting_block=NULL,
            acceptance_daa=NULL,reward_sompi=NULL WHERE txid=? AND status='confirmed' AND accepting_block=?",
            params![txid,orphan_anchor])?;
        ensure!(changed == 1, "matching confirmed anchor missing");
        Ok(())
    }

    /// Return jobs with live intents and whether a shared Stake spend is reserved.
    pub fn pending_summary(&self) -> Result<(BTreeSet<String>, bool)> {
        let mut statement = self.db.prepare(
            "SELECT job_id,operation FROM intents WHERE status IN ('prepared','send_started')",
        )?;
        let mut jobs = BTreeSet::new();
        let mut stake_busy = false;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (job, operation) = row?;
            jobs.insert(job);
            stake_busy |= matches!(operation.as_str(), "receipt" | "admit");
        }
        Ok((jobs, stake_busy))
    }

    pub fn pending(&self) -> Result<Vec<PendingIntent>> {
        self.pending_page(None, usize::MAX)
    }

    /// Stable keyset page; a final empty page ends a reconciliation pass.
    pub fn pending_page(
        &self,
        after_txid: Option<&str>,
        limit: usize,
    ) -> Result<Vec<PendingIntent>> {
        ensure!(limit > 0, "page limit must be positive");
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self.db.prepare(
            "SELECT txid,job_id,operation,head_outpoint,pre_submit_anchor,unsigned_json,status,node_key,admission_previous_pool_sompi
            FROM intents WHERE status IN ('prepared','send_started') AND txid>? ORDER BY txid LIMIT ?",
        )?;
        stmt.query_map(params![after_txid.unwrap_or(""), limit], |row| {
            let raw: String = row.get(5)?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                raw,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, Option<u64>>(8)?,
            ))
        })?
        .map(|row| {
            let (
                txid,
                job_id,
                operation,
                head_outpoint,
                pre_submit_anchor,
                raw,
                status,
                node_key,
                admission_previous_pool_sompi,
            ) = row?;
            Ok(PendingIntent {
                intent: PreparedIntent {
                    txid,
                    job_id,
                    operation,
                    head_outpoint,
                    pre_submit_anchor,
                    node_key,
                    admission_previous_pool_sompi,
                    unsigned_transaction: serde_json::from_str(&raw)?,
                },
                status,
            })
        })
        .collect()
    }

    pub fn confirmed(&self) -> Result<Vec<ConfirmedIntent>> {
        let mut rows = self.confirmed_page(None, usize::MAX)?;
        rows.sort_by(|a, b| {
            (a.proof.acceptance_daa_score, &a.intent.txid)
                .cmp(&(b.proof.acceptance_daa_score, &b.intent.txid))
        });
        Ok(rows)
    }

    /// Stable keyset page for bounded orphan auditing.
    pub fn confirmed_page(
        &self,
        after_txid: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ConfirmedIntent>> {
        ensure!(limit > 0, "page limit must be positive");
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self.db.prepare(
            "SELECT txid,job_id,operation,head_outpoint,pre_submit_anchor,unsigned_json,
             accepting_block,acceptance_daa,reward_sompi,node_key,admission_previous_pool_sompi
             FROM intents WHERE status='confirmed' AND txid>? ORDER BY txid LIMIT ?",
        )?;
        stmt.query_map(params![after_txid.unwrap_or(""), limit], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, u64>(7)?,
                row.get::<_, u64>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, Option<u64>>(10)?,
            ))
        })?
        .map(|row| {
            let (
                txid,
                job_id,
                operation,
                head_outpoint,
                pre_submit_anchor,
                raw,
                anchor,
                daa,
                reward,
                node_key,
                admission_previous_pool_sompi,
            ) = row?;
            Ok(ConfirmedIntent {
                intent: PreparedIntent {
                    txid,
                    job_id,
                    operation,
                    head_outpoint,
                    pre_submit_anchor,
                    node_key,
                    admission_previous_pool_sompi,
                    unsigned_transaction: serde_json::from_str(&raw)?,
                },
                proof: AcceptedProof {
                    accepting_block: anchor,
                    acceptance_daa_score: daa,
                    reward_sompi: reward,
                },
            })
        })
        .collect()
    }

    pub fn has_unresolved(&self) -> Result<bool> {
        self.db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM intents WHERE status IN ('prepared','send_started'))",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
    }

    pub fn pending_identity(&self, txid: &str) -> Result<Option<(String, String, String)>> {
        self.db.query_row("SELECT job_id,operation,pre_submit_anchor FROM intents WHERE txid=? AND status='send_started'", [txid], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(Into::into)
    }

    pub fn confirmed_block(&self, txid: &str) -> Result<Option<String>> {
        self.db
            .query_row(
                "SELECT accepting_block FROM intents WHERE txid=? AND status='confirmed'",
                [txid],
                |r| r.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn reserved_outpoints(&self) -> Result<BTreeSet<String>> {
        let mut stmt = self.db.prepare("SELECT outpoint FROM reservations")?;
        Ok(stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn reorg_cursor(&self) -> Result<Option<String>> {
        self.db
            .query_row(
                "SELECT value FROM meta WHERE key='reorg_cursor'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn set_reorg_cursor(&mut self, cursor: &str) -> Result<()> {
        ensure!(valid_hash(cursor), "invalid reorg cursor");
        self.db.execute(
            "INSERT INTO meta(key,value) VALUES('reorg_cursor',?)",
            [cursor],
        )?;
        Ok(())
    }

    /// Apply every accepted-anchor rollback and the new selected-chain cursor in one WAL commit.
    pub fn apply_reorg(&mut self, removed: &BTreeSet<String>, new_cursor: &str) -> Result<usize> {
        ensure!(valid_hash(new_cursor), "invalid reorg cursor");
        ensure!(
            removed.iter().all(|hash| valid_hash(hash)),
            "invalid removed block hash"
        );
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut changed = 0;
        for hash in removed {
            changed += tx.execute(
                "UPDATE intents SET status='send_started',accepting_block=NULL,acceptance_daa=NULL,reward_sompi=NULL \
                 WHERE status='confirmed' AND accepting_block=?", [hash]
            )?;
        }
        tx.execute(
            "INSERT INTO meta(key,value) VALUES('reorg_cursor',?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [new_cursor],
        )?;
        tx.commit()?;
        Ok(changed)
    }

    /// Record continuous absence from the live indexer; retain observations across the reorg horizon.
    pub fn note_open_jobs(
        &mut self,
        open_ids: &BTreeSet<String>,
        current_daa: u64,
        reorg_horizon: u64,
    ) -> Result<usize> {
        ensure!(
            current_daa > 0 && reorg_horizon > 0,
            "invalid observation horizon"
        );
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut removed = 0;
        let rows: Vec<(String, Option<u64>)> = {
            let mut stmt =
                tx.prepare("SELECT DISTINCT job_id,missing_since_daa FROM observations")?;
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        for (job_id, missing_since) in rows {
            if open_ids.contains(&job_id) {
                tx.execute(
                    "UPDATE observations SET missing_since_daa=NULL WHERE job_id=?",
                    [&job_id],
                )?;
                continue;
            }
            let first = match missing_since {
                Some(daa) if daa <= current_daa => daa,
                _ => {
                    tx.execute(
                        "UPDATE observations SET missing_since_daa=? WHERE job_id=?",
                        params![current_daa, job_id],
                    )?;
                    current_daa
                }
            };
            if current_daa.saturating_sub(first) <= reorg_horizon {
                continue;
            }
            let unresolved: i64 = tx.query_row(
                "SELECT COUNT(*) FROM intents WHERE job_id=? AND status IN ('prepared','send_started')",
                [&job_id],
                |row| row.get(0),
            )?;
            if unresolved == 0 {
                removed += tx.execute("DELETE FROM observations WHERE job_id=?", [&job_id])?;
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    pub fn earned_reward_sompi(&self) -> Result<u64> {
        let compacted: String = self.db.query_row(
            "SELECT value FROM meta WHERE key='earned_compacted_sompi'",
            [],
            |row| row.get(0),
        )?;
        let live: i64 = self.db.query_row(
            "SELECT COALESCE(SUM(reward_sompi),0) FROM intents WHERE status='confirmed'",
            [],
            |row| row.get(0),
        )?;
        compacted
            .parse::<u64>()?
            .checked_add(u64::try_from(live)?)
            .context("reward total overflow")
    }

    /// Compact only confirmations audited after the durable recovery cursor
    /// had advanced beyond their accepting block.
    pub fn prune_audited_before(
        &mut self,
        safe_daa: u64,
        audited: &std::collections::BTreeSet<String>,
    ) -> Result<Vec<String>> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut reward = 0u64;
        let mut removed = 0usize;
        let batch: Vec<String> = audited.iter().take(64).cloned().collect();
        for txid in &batch {
            let row: Option<(u64, u64)> = tx.query_row(
                "SELECT acceptance_daa,reward_sompi FROM intents WHERE txid=? AND status='confirmed'",
                [txid],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional()?;
            if let Some((daa, amount)) = row {
                if daa < safe_daa {
                    reward = reward
                        .checked_add(amount)
                        .context("compacted reward overflow")?;
                    removed += tx.execute("DELETE FROM intents WHERE txid=? AND status='confirmed' AND acceptance_daa<?", params![txid, safe_daa])?;
                }
            }
        }
        let current: String = tx.query_row(
            "SELECT value FROM meta WHERE key='earned_compacted_sompi'",
            [],
            |row| row.get(0),
        )?;
        let next = current
            .parse::<u64>()?
            .checked_add(reward)
            .context("compacted reward overflow")?;
        tx.execute(
            "UPDATE meta SET value=? WHERE key='earned_compacted_sompi'",
            [next.to_string()],
        )?;
        tx.commit()?;
        debug_assert!(removed <= batch.len());
        Ok(batch)
    }
}

fn read_frozen(db: &Connection, job_id: &str, node_key: &str) -> Result<Option<FrozenObservation>> {
    db.query_row(
        "SELECT manifest_hash,query_at,collected_at,source_index,selected_value
        FROM observations WHERE job_id=? AND node_key=?",
        params![job_id, node_key],
        |row| {
            Ok(FrozenObservation {
                job_id: job_id.into(),
                node_key: node_key.into(),
                manifest_hash: row.get(0)?,
                query_at: row.get(1)?,
                collected_at: row.get(2)?,
                selected_source_index: row.get(3)?,
                selected_value: row.get(4)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

fn valid_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod page_tests {
    use super::*;
    #[test]
    fn compaction_keeps_unaudited_confirmations_and_reward() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        for i in 1..=2 {
            let txid = format!("{i:064x}");
            let intent = PreparedIntent {
                txid: txid.clone(),
                job_id: format!("job{i}"),
                operation: "receipt".into(),
                head_outpoint: format!("head{i}"),
                pre_submit_anchor: "aa".repeat(32),
                node_key: "bb".repeat(32),
                admission_previous_pool_sompi: None,
                unsigned_transaction: serde_json::json!({}),
            };
            assert!(
                store
                    .reserve_intent(&intent, &[format!("input{i}")])
                    .unwrap()
            );
            store.mark_send_started(&txid).unwrap();
            store
                .confirm(
                    &txid,
                    &AcceptedProof {
                        accepting_block: "cc".repeat(32),
                        acceptance_daa_score: 42,
                        reward_sompi: 0,
                    },
                )
                .unwrap();
        }
        let audited = [format!("{:064x}", 1)].into_iter().collect();
        assert_eq!(store.prune_audited_before(43, &audited).unwrap().len(), 1);
        assert_eq!(store.confirmed_page(None, 10).unwrap().len(), 1);
        assert_eq!(store.earned_reward_sompi().unwrap(), 0);
    }
    #[test]
    fn restart_preserves_sent_intent_and_input_reservation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.db");
        let intent = PreparedIntent {
            txid: "11".repeat(32),
            job_id: "job".into(),
            operation: "receipt".into(),
            head_outpoint: "head".into(),
            pre_submit_anchor: "aa".repeat(32),
            node_key: "bb".repeat(32),
            admission_previous_pool_sompi: None,
            unsigned_transaction: serde_json::json!({}),
        };
        {
            let mut store = Store::open(&path).unwrap();
            assert!(store.reserve_intent(&intent, &["input".into()]).unwrap());
            store.mark_send_started(&intent.txid).unwrap();
        }
        let mut store = Store::open(&path).unwrap();
        assert_eq!(
            store.pending_page(None, 1).unwrap()[0].status,
            "send_started"
        );
        assert!(store.mark_send_started(&intent.txid).is_err());
        assert!(store.cancel_prepared(&intent.txid).is_err());
        assert!(store.reserved_outpoints().unwrap().contains("input"));
        store
            .confirm(
                &intent.txid,
                &AcceptedProof {
                    accepting_block: "cc".repeat(32),
                    acceptance_daa_score: 42,
                    reward_sompi: 0,
                },
            )
            .unwrap();
        assert_eq!(
            store.confirmed_page(None, 1).unwrap()[0].intent.txid,
            intent.txid
        );
    }

    #[test]
    fn pending_summary_includes_prepared_and_sent_without_parsing_unsigned_json() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        for (i, operation) in [(1, "activate"), (2, "receipt"), (3, "admit")] {
            let intent = PreparedIntent {
                txid: format!("{i:064x}"),
                job_id: format!("job{i}"),
                operation: operation.into(),
                head_outpoint: format!("head{i}"),
                pre_submit_anchor: "aa".repeat(32),
                node_key: "bb".repeat(32),
                admission_previous_pool_sompi: if operation == "admit" { Some(1) } else { None },
                unsigned_transaction: serde_json::json!({}),
            };
            assert!(
                store
                    .reserve_intent(&intent, &[format!("input{i}")])
                    .unwrap()
            );
            if i == 2 {
                store.mark_send_started(&intent.txid).unwrap();
            }
        }
        store
            .db
            .execute("UPDATE intents SET unsigned_json='invalid'", [])
            .unwrap();
        let (jobs, stake_busy) = store.pending_summary().unwrap();
        assert_eq!(
            jobs,
            ["job1".to_string(), "job2".to_string(), "job3".to_string()]
                .into_iter()
                .collect()
        );
        assert!(stake_busy);
        store
            .db
            .execute("DELETE FROM intents WHERE job_id IN ('job2','job3')", [])
            .unwrap();
        assert_eq!(
            store.pending_summary().unwrap(),
            (["job1".to_string()].into_iter().collect(), false)
        );
    }

    #[test]
    fn pending_pages_visit_all_intents_in_stable_bounded_order() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        for i in 0..300 {
            let intent = PreparedIntent {
                txid: format!("{i:064x}"),
                job_id: format!("job{i}"),
                operation: "receipt".into(),
                head_outpoint: format!("head{i}"),
                pre_submit_anchor: "aa".repeat(32),
                node_key: "bb".repeat(32),
                admission_previous_pool_sompi: None,
                unsigned_transaction: serde_json::json!({}),
            };
            assert!(
                store
                    .reserve_intent(&intent, &[format!("input{i}")])
                    .unwrap()
            );
            store.mark_send_started(&intent.txid).unwrap();
        }
        let mut cursor = None;
        let mut seen = Vec::new();
        loop {
            let page = store.pending_page(cursor.as_deref(), 17).unwrap();
            assert!(page.len() <= 17);
            if page.is_empty() {
                break;
            }
            cursor = Some(page.last().unwrap().intent.txid.clone());
            seen.extend(page.into_iter().map(|p| p.intent.txid));
        }
        assert_eq!(seen.len(), 300);
        assert!(seen.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(store.reserved_outpoints().unwrap().len(), 300);
    }
}
