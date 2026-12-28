//! Durable frozen answers and one-shot financial intents. No private key lives here.
use crate::recovery::{CONFLICT_CONFIRMATIONS, SelectedConflict};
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingDetail {
    pub txid: String,
    pub operation: String,
    pub head_outpoint: String,
    pub status: String,
    pub selected_conflict_observed: bool,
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
             CREATE TABLE IF NOT EXISTS job_prices (
                 job_id TEXT PRIMARY KEY, reward INTEGER NOT NULL CHECK(reward BETWEEN 100000000 AND 200000000)
             );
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
             CREATE INDEX IF NOT EXISTS intents_job_head ON intents(job_id,head_outpoint);
             CREATE TABLE IF NOT EXISTS not_submitted_intents (
                 txid TEXT PRIMARY KEY, job_id TEXT NOT NULL,
                 operation TEXT NOT NULL, head_outpoint TEXT NOT NULL,
                 missing_since_daa INTEGER
             );
             CREATE INDEX IF NOT EXISTS not_submitted_job_head ON not_submitted_intents(job_id,head_outpoint,operation);
             CREATE TABLE IF NOT EXISTS receipt_returns (
                 admission TEXT PRIMARY KEY, funding TEXT NOT NULL UNIQUE,
                 txid TEXT NOT NULL UNIQUE, fee INTEGER NOT NULL,
                 anchor TEXT NOT NULL, accepted TEXT
             );
             CREATE TABLE IF NOT EXISTS reservations (
                 outpoint TEXT PRIMARY KEY, txid TEXT NOT NULL REFERENCES intents(txid) ON DELETE CASCADE
             );
             CREATE TABLE IF NOT EXISTS released_reservations (
                 outpoint TEXT NOT NULL, txid TEXT NOT NULL REFERENCES intents(txid) ON DELETE CASCADE,
                 PRIMARY KEY(outpoint,txid)
             );
             CREATE INDEX IF NOT EXISTS released_reservations_txid ON released_reservations(txid);
             CREATE TABLE IF NOT EXISTS conflict_scans (
                 txid TEXT PRIMARY KEY REFERENCES intents(txid) ON DELETE CASCADE,
                 cursor TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS conflicts (
                 txid TEXT PRIMARY KEY REFERENCES intents(txid) ON DELETE CASCADE,
                 spender_txid TEXT NOT NULL, spent_outpoint TEXT NOT NULL,
                 accepting_block TEXT NOT NULL,
                 acceptance_blue_score INTEGER NOT NULL,
                 checked_blue_score INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS conflicts_accepting_block ON conflicts(accepting_block);
             CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT OR IGNORE INTO meta(key,value) VALUES('schema_version','2');
             INSERT OR IGNORE INTO meta(key,value) VALUES('earned_compacted_sompi','0');",
        )?;
        let has_tombstone_horizon = {
            let mut columns = db.prepare("PRAGMA table_info(not_submitted_intents)")?;
            let names = columns
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            names.iter().any(|name| name == "missing_since_daa")
        };
        if !has_tombstone_horizon {
            db.execute(
                "ALTER TABLE not_submitted_intents ADD COLUMN missing_since_daa INTEGER",
                [],
            )?;
        }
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
    pub fn expected_reward(&self, txid: &str) -> Result<u64> {
        Ok(self.db.query_row("SELECT COALESCE(p.reward,?2) FROM intents i LEFT JOIN job_prices p ON p.job_id=i.job_id WHERE i.txid=?1 AND i.operation='admit'",params![txid,REWARD_SOMPI],|r|r.get(0))?)
    }
    pub fn reserve_intent(&mut self, intent: &PreparedIntent, inputs: &[String]) -> Result<bool> {
        self.reserve_priced(intent, inputs, REWARD_SOMPI)
    }
    pub fn reserve_priced(
        &mut self,
        intent: &PreparedIntent,
        inputs: &[String],
        reward: u64,
    ) -> Result<bool> {
        ensure!(
            (100_000_000..=REWARD_SOMPI).contains(&reward),
            "invalid reward"
        );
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
        tx.execute(
            "INSERT OR IGNORE INTO job_prices(job_id,reward) VALUES(?,?)",
            params![intent.job_id, reward],
        )?;
        let agreed: u64 = tx.query_row(
            "SELECT reward FROM job_prices WHERE job_id=?",
            [&intent.job_id],
            |r| r.get(0),
        )?;
        ensure!(agreed == reward, "job reward changed");
        let terminal: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM not_submitted_intents WHERE txid=?)",
            [&intent.txid],
            |row| row.get(0),
        )?;
        ensure!(!terminal, "transaction ID was already proven not submitted");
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
            let mut statement = tx.prepare(
                "SELECT outpoint FROM reservations WHERE txid=? UNION ALL SELECT outpoint FROM released_reservations WHERE txid=? ORDER BY outpoint",
            )?;
            let saved: Vec<String> = statement
                .query_map(params![intent.txid, intent.txid], |row| row.get(0))?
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
                    "SELECT txid FROM reservations WHERE outpoint=?1 UNION SELECT txid FROM receipt_returns WHERE funding=?1",
                    [outpoint],
                    |row| row.get(0),
                )
                .optional()?;
            if owner.is_some() {
                return Ok(false);
            }
            let unresolved_archived_owner: Option<String> = tx
                .query_row(
                    "SELECT r.txid FROM released_reservations r LEFT JOIN conflicts c ON c.txid=r.txid WHERE r.outpoint=? AND c.txid IS NULL LIMIT 1",
                    [outpoint],
                    |row| row.get(0),
                )
                .optional()?;
            if unresolved_archived_owner.is_some() {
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

    /// Only a Signer reply that proves no submit call occurred may use this
    /// transition. Keep a one-shot identity while cascading input release.
    pub fn mark_not_submitted(&mut self, txid: &str) -> Result<()> {
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "INSERT INTO not_submitted_intents(txid,job_id,operation,head_outpoint)
             SELECT txid,job_id,operation,head_outpoint FROM intents
             WHERE txid=? AND status='send_started'",
            [txid],
        )?;
        ensure!(changed == 1, "sent intent missing for no-submission proof");
        let deleted = tx.execute(
            "DELETE FROM intents WHERE txid=? AND status='send_started'",
            [txid],
        )?;
        ensure!(
            deleted == 1,
            "sent intent changed before terminal transition"
        );
        tx.commit()?;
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
        let expected: u64 = if operation == "admit" {
            tx.query_row("SELECT COALESCE(p.reward,?2) FROM intents i LEFT JOIN job_prices p ON p.job_id=i.job_id WHERE i.txid=?1",params![txid,REWARD_SOMPI],|r|r.get(0))?
        } else {
            0
        };
        if operation == "admit" {
            let unsigned: Value = serde_json::from_str(&unsigned_json)?;
            let previous = previous_pool.context("admission previous pool missing")?;
            let next_raw = unsigned["outputs"][2]["amount"]
                .as_str()
                .context("admission next pool missing")?;
            let next = next_raw.parse::<u64>()?;
            ensure!(next.to_string() == next_raw, "noncanonical admission pool");
            crate::worker::validate_admission_reward(
                &unsigned, &node_key, previous, next, expected,
            )?;
        }

        ensure!(
            proof.reward_sompi == expected,
            "accepted reward differs from operation"
        );
        tx.execute("DELETE FROM conflicts WHERE txid=?", [txid])?;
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
            "SELECT i.job_id,i.operation FROM intents i LEFT JOIN conflicts c ON c.txid=i.txid
             WHERE i.status IN ('prepared','send_started') AND c.txid IS NULL",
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

    /// A confirmed receipt does not spend the job head, so admission may use
    /// that same head. Every other durable attempt continues to block it.
    pub fn has_attempt_for_head(&self, job_id: &str, head_outpoint: &str) -> Result<bool> {
        self.db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM intents WHERE job_id=? AND head_outpoint=? AND NOT (operation='receipt' AND status='confirmed'))
                    OR EXISTS(SELECT 1 FROM not_submitted_intents WHERE job_id=? AND head_outpoint=?)",
                params![job_id, head_outpoint, job_id, head_outpoint],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }

    /// Preserve a one-shot guard for each operation even after confirmation.
    pub fn has_operation_attempt_for_head(
        &self,
        job_id: &str,
        head_outpoint: &str,
        operation: &str,
    ) -> Result<bool> {
        self.db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM intents WHERE job_id=? AND head_outpoint=? AND operation=?)
                    OR EXISTS(SELECT 1 FROM not_submitted_intents WHERE job_id=? AND head_outpoint=? AND operation=?)",
                params![job_id, head_outpoint, operation, job_id, head_outpoint, operation],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }

    /// Fetch only the named job's unresolved intents; a proven conflict remains visible here.
    pub fn pending_detail(&self, job_id: &str) -> Result<Vec<PendingDetail>> {
        let mut stmt = self.db.prepare(
            "SELECT i.txid,i.operation,i.head_outpoint,i.status,c.txid IS NOT NULL
             FROM intents i LEFT JOIN conflicts c ON c.txid=i.txid
             WHERE i.job_id=? AND i.status IN ('prepared','send_started') ORDER BY i.txid",
        )?;
        stmt.query_map([job_id], |row| {
            Ok(PendingDetail {
                txid: row.get(0)?,
                operation: row.get(1)?,
                head_outpoint: row.get(2)?,
                status: row.get(3)?,
                selected_conflict_observed: row.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()
        .map_err(Into::into)
    }

    /// None means no durable scan progress; callers resume at the immutable pre-submit anchor.
    pub fn conflict_scan_cursor(&self, txid: &str) -> Result<Option<String>> {
        self.db
            .query_row(
                "SELECT cursor FROM conflict_scans WHERE txid=?",
                [txid],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    /// Exact immutable inputs of a sent intent, including inputs archived by a
    /// provisional conflict whose accepting block may later be orphaned.
    pub fn reserved_inputs_for_intent(&self, txid: &str) -> Result<Vec<String>> {
        let status: String = self
            .db
            .query_row("SELECT status FROM intents WHERE txid=?", [txid], |row| {
                row.get(0)
            })
            .context("conflict scan intent missing")?;
        ensure!(
            status == "send_started",
            "conflict scan requires sent intent"
        );
        let mut stmt = self
            .db
            .prepare("SELECT outpoint FROM reservations WHERE txid=? UNION SELECT outpoint FROM released_reservations WHERE txid=? ORDER BY outpoint")?;
        let inputs = stmt
            .query_map(params![txid, txid], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        ensure!(!inputs.is_empty(), "sent intent has no active reservations");
        Ok(inputs)
    }

    /// Persist only a caller-verified selected-chain continuation, with compare-and-swap.
    pub fn advance_conflict_scan(
        &mut self,
        txid: &str,
        expected_cursor: Option<&str>,
        next_cursor: &str,
    ) -> Result<()> {
        ensure!(
            valid_hash(txid) && valid_hash(next_cursor),
            "invalid conflict scan cursor"
        );
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let status: String = tx
            .query_row("SELECT status FROM intents WHERE txid=?", [txid], |row| {
                row.get(0)
            })
            .context("conflict scan intent missing")?;
        ensure!(
            status == "send_started",
            "conflict scan requires sent intent"
        );
        let current: Option<String> = tx
            .query_row(
                "SELECT cursor FROM conflict_scans WHERE txid=?",
                [txid],
                |row| row.get(0),
            )
            .optional()?;
        ensure!(
            current.as_deref() == expected_cursor,
            "conflict scan cursor changed"
        );
        tx.execute(
            "INSERT INTO conflict_scans(txid,cursor) VALUES(?,?) ON CONFLICT(txid) DO UPDATE SET cursor=excluded.cursor",
            params![txid,next_cursor],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Record a foreign spend of an actual intent input observed in two selected-DAG views.
    /// This is provisional and may roll back on reorg; the sent intent and
    /// archived input ownership remain durable.
    pub fn mark_selected_conflict(&mut self, txid: &str, proof: &SelectedConflict) -> Result<()> {
        ensure!(valid_hash(txid), "invalid original transaction ID");
        ensure!(
            valid_hash(&proof.spender_txid) && proof.spender_txid != txid,
            "invalid foreign spender transaction ID"
        );
        ensure!(
            valid_hash(&proof.accepting_block),
            "invalid conflict accepting block"
        );
        ensure!(
            proof.acceptance_blue_score > 0,
            "conflict acceptance score missing"
        );
        ensure!(
            proof
                .checked_blue_score
                .checked_sub(proof.acceptance_blue_score)
                .is_some_and(|distance| distance > CONFLICT_CONFIRMATIONS),
            "foreign spend lacks selected-DAG confirmation depth"
        );
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let status: String = tx
            .query_row("SELECT status FROM intents WHERE txid=?", [txid], |row| {
                row.get(0)
            })
            .context("sent intent missing for conflict proof")?;
        ensure!(
            status == "send_started",
            "conflict proof requires sent intent"
        );
        let owned: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM reservations WHERE outpoint=? AND txid=?)
                    OR EXISTS(SELECT 1 FROM released_reservations WHERE outpoint=? AND txid=?)",
            params![proof.spent_outpoint, txid, proof.spent_outpoint, txid],
            |row| row.get(0),
        )?;
        ensure!(owned, "foreign spend is not of a reserved intent input");
        tx.execute(
            "INSERT OR IGNORE INTO conflicts(txid,spender_txid,spent_outpoint,accepting_block,acceptance_blue_score,checked_blue_score) VALUES(?,?,?,?,?,?)",
            params![txid,proof.spender_txid,proof.spent_outpoint,proof.accepting_block,proof.acceptance_blue_score,proof.checked_blue_score],
        )?;
        let saved: (String,String,String,u64,u64) = tx.query_row(
            "SELECT spender_txid,spent_outpoint,accepting_block,acceptance_blue_score,checked_blue_score FROM conflicts WHERE txid=?",
            [txid],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)),
        )?;
        ensure!(
            saved
                == (
                    proof.spender_txid.clone(),
                    proof.spent_outpoint.clone(),
                    proof.accepting_block.clone(),
                    proof.acceptance_blue_score,
                    proof.checked_blue_score,
                ),
            "conflicting proof differs from durable marker"
        );
        // The foreign accepted spend conflicts with this transaction in the
        // observed selected DAG. Preserve the spent input and archive the
        // other reservations for reorg recovery while allowing reuse now.
        tx.execute(
            "INSERT OR IGNORE INTO released_reservations(outpoint,txid) SELECT outpoint,txid FROM reservations WHERE txid=? AND outpoint<>?",
            params![txid,proof.spent_outpoint],
        )?;
        tx.execute(
            "DELETE FROM reservations WHERE txid=? AND outpoint<>?",
            params![txid, proof.spent_outpoint],
        )?;
        tx.commit()?;
        Ok(())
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
            "SELECT i.txid,i.job_id,i.operation,i.head_outpoint,i.pre_submit_anchor,i.unsigned_json,i.status,i.node_key,i.admission_previous_pool_sompi
            FROM intents i LEFT JOIN conflicts c ON c.txid=i.txid
            WHERE i.status IN ('prepared','send_started') AND c.txid IS NULL AND i.txid>? ORDER BY i.txid LIMIT ?",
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

    /// Scheduling hint only; the live job and stake remain authoritative.
    pub fn has_confirmed_receipt(&self, job_id: &str) -> Result<bool> {
        self.db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM intents WHERE job_id=? AND operation='receipt' AND status='confirmed')",
                [job_id],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }

    /// Scheduling hint only; a reorg changes confirmed status back to sent.
    pub fn has_confirmed_admit(&self, job_id: &str) -> Result<bool> {
        self.db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM intents WHERE job_id=? AND operation='admit' AND status='confirmed')",
                [job_id],
                |row| row.get(0),
            )
            .map_err(Into::into)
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
                "SELECT EXISTS(SELECT 1 FROM intents i LEFT JOIN conflicts c ON c.txid=i.txid WHERE i.status IN ('prepared','send_started') AND c.txid IS NULL)",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
    }

    pub fn pending_identity(&self, txid: &str) -> Result<Option<(String, String, String)>> {
        self.db.query_row("SELECT job_id,operation,pre_submit_anchor FROM intents WHERE txid=? AND status='send_started'", [txid], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional().map_err(Into::into)
    }

    pub(crate) fn for_reclaim(&self, txid: &str) -> Result<ConfirmedIntent> {
        let row=self.db.query_row("SELECT job_id,operation,head_outpoint,pre_submit_anchor,node_key,admission_previous_pool_sompi,unsigned_json,accepting_block,acceptance_daa,reward_sompi FROM intents WHERE txid=? AND status='confirmed'",[txid],|r|{
            Ok((PreparedIntent{txid:txid.into(),job_id:r.get(0)?,operation:r.get(1)?,head_outpoint:r.get(2)?,pre_submit_anchor:r.get(3)?,node_key:r.get(4)?,admission_previous_pool_sompi:r.get(5)?,unsigned_transaction:Value::Null},r.get::<_,String>(6)?,AcceptedProof{accepting_block:r.get(7)?,acceptance_daa_score:r.get(8)?,reward_sompi:r.get(9)?}))
        })?;
        let (mut intent, raw, proof) = row;
        intent.unsigned_transaction = serde_json::from_str(&raw)?;
        Ok(ConfirmedIntent { intent, proof })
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
        let mut stmt = self.db.prepare(
            "SELECT funding FROM receipt_returns UNION SELECT outpoint FROM reservations UNION SELECT r.outpoint FROM released_reservations r LEFT JOIN conflicts c ON c.txid=r.txid WHERE c.txid IS NULL",
        )?;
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
            tx.execute("DELETE FROM conflicts WHERE accepting_block=?", [hash])?;
            tx.execute("DELETE FROM conflict_scans WHERE cursor=?", [hash])?;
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
                "SELECT COUNT(*) FROM intents i LEFT JOIN conflicts c ON c.txid=i.txid WHERE i.job_id=? AND i.status IN ('prepared','send_started') AND c.txid IS NULL",
                [&job_id],
                |row| row.get(0),
            )?;
            if unresolved == 0 {
                removed += tx.execute("DELETE FROM observations WHERE job_id=?", [&job_id])?;
            }
        }
        let tombstones: Vec<(String, String, Option<u64>)> = {
            let mut stmt =
                tx.prepare("SELECT txid,job_id,missing_since_daa FROM not_submitted_intents")?;
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?
        };
        for (txid, job_id, missing_since) in tombstones {
            if open_ids.contains(&job_id) {
                if missing_since.is_some() {
                    tx.execute(
                        "UPDATE not_submitted_intents SET missing_since_daa=NULL WHERE txid=?",
                        [&txid],
                    )?;
                }
                continue;
            }
            let first = match missing_since {
                Some(daa) if daa <= current_daa => daa,
                _ => {
                    tx.execute(
                        "UPDATE not_submitted_intents SET missing_since_daa=? WHERE txid=?",
                        params![current_daa, txid],
                    )?;
                    current_daa
                }
            };
            if current_daa.saturating_sub(first) > reorg_horizon {
                removed += tx.execute("DELETE FROM not_submitted_intents WHERE txid=?", [&txid])?;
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
    fn confirmed_receipt_hint_follows_journal_confirmation_and_reorg() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let (intent, head) = conflict_intent();

        assert!(!store.has_confirmed_receipt("job").unwrap());
        assert!(store.reserve_intent(&intent, &[head]).unwrap());
        assert!(!store.has_confirmed_receipt("job").unwrap());
        store.mark_send_started(&intent.txid).unwrap();
        assert!(!store.has_confirmed_receipt("job").unwrap());
        store
            .confirm(
                &intent.txid,
                &AcceptedProof {
                    accepting_block: "ee".repeat(32),
                    acceptance_daa_score: 300,
                    reward_sompi: 0,
                },
            )
            .unwrap();
        assert!(store.has_confirmed_receipt("job").unwrap());
        assert!(!store.has_confirmed_receipt("another-job").unwrap());
        store
            .rollback_confirmation(&intent.txid, &"ee".repeat(32))
            .unwrap();
        assert!(!store.has_confirmed_receipt("job").unwrap());
    }

    #[test]
    fn confirmed_receipt_alone_does_not_block_same_head_admission() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let (receipt, head) = conflict_intent();
        assert!(
            store
                .reserve_intent(&receipt, &["receipt-input".into()])
                .unwrap()
        );
        assert!(store.has_attempt_for_head("job", &head).unwrap());
        store.mark_send_started(&receipt.txid).unwrap();
        assert!(store.has_attempt_for_head("job", &head).unwrap());
        store
            .confirm(
                &receipt.txid,
                &AcceptedProof {
                    accepting_block: "ee".repeat(32),
                    acceptance_daa_score: 300,
                    reward_sompi: 0,
                },
            )
            .unwrap();
        assert!(!store.has_attempt_for_head("job", &head).unwrap());
        assert!(!store.has_attempt_for_head("another-job", &head).unwrap());
        store
            .rollback_confirmation(&receipt.txid, &"ee".repeat(32))
            .unwrap();
        assert!(store.has_attempt_for_head("job", &head).unwrap());
    }

    #[test]
    fn confirmed_admit_hint_follows_journal_confirmation_and_reorg() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let (mut admit, head) = conflict_intent();
        admit.operation = "admit".into();
        admit.admission_previous_pool_sompi = Some(0);
        assert!(!store.has_confirmed_admit("job").unwrap());
        assert!(store.reserve_intent(&admit, &[head]).unwrap());
        assert!(!store.has_confirmed_admit("job").unwrap());
        store.mark_send_started(&admit.txid).unwrap();
        assert!(!store.has_confirmed_admit("job").unwrap());
        // The confirmation method validates the full admission transaction;
        // use the journal row to model an already validated accepted intent.
        store
            .db
            .execute(
                "UPDATE intents SET status='confirmed',accepting_block=?,acceptance_daa=?,reward_sompi=? WHERE txid=?",
                params!["ee".repeat(32), 300, REWARD_SOMPI, admit.txid],
            )
            .unwrap();
        assert!(store.has_confirmed_admit("job").unwrap());
        assert!(!store.has_confirmed_admit("another-job").unwrap());
        store
            .rollback_confirmation(&admit.txid, &"ee".repeat(32))
            .unwrap();
        assert!(!store.has_confirmed_admit("job").unwrap());
    }

    #[test]
    fn operation_attempt_query_preserves_duplicate_guards_on_same_head() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let (receipt, head) = conflict_intent();
        assert!(
            store
                .reserve_intent(&receipt, &["receipt-input".into()])
                .unwrap()
        );
        store.mark_send_started(&receipt.txid).unwrap();
        store
            .confirm(
                &receipt.txid,
                &AcceptedProof {
                    accepting_block: "ee".repeat(32),
                    acceptance_daa_score: 300,
                    reward_sompi: 0,
                },
            )
            .unwrap();
        assert!(
            store
                .has_operation_attempt_for_head("job", &head, "receipt")
                .unwrap()
        );
        assert!(
            !store
                .has_operation_attempt_for_head("job", &head, "admit")
                .unwrap()
        );

        let mut admit = receipt.clone();
        admit.txid = "33".repeat(32);
        admit.operation = "admit".into();
        admit.admission_previous_pool_sompi = Some(0);
        assert!(
            store
                .reserve_intent(&admit, &["admit-input".into()])
                .unwrap()
        );
        assert!(store.has_attempt_for_head("job", &head).unwrap());
        assert!(
            store
                .has_operation_attempt_for_head("job", &head, "admit")
                .unwrap()
        );
        assert!(
            !store
                .has_operation_attempt_for_head("another-job", &head, "admit")
                .unwrap()
        );
        store.cancel_prepared(&admit.txid).unwrap();
        assert!(!store.has_attempt_for_head("job", &head).unwrap());
    }

    fn conflict_intent() -> (PreparedIntent, String) {
        let head = format!("{}:0", "aa".repeat(32));
        (
            PreparedIntent {
                txid: "11".repeat(32),
                job_id: "job".into(),
                operation: "receipt".into(),
                head_outpoint: head.clone(),
                pre_submit_anchor: "bb".repeat(32),
                node_key: "cc".repeat(32),
                admission_previous_pool_sompi: None,
                unsigned_transaction: serde_json::json!({}),
            },
            head,
        )
    }

    fn selected_conflict(head: &str) -> crate::recovery::SelectedConflict {
        crate::recovery::SelectedConflict {
            spender_txid: "22".repeat(32),
            spent_outpoint: head.into(),
            accepting_block: "dd".repeat(32),
            acceptance_blue_score: 100,
            checked_blue_score: 111,
        }
    }

    #[test]
    fn receipt_conflict_requires_an_actual_reserved_input_and_reorg_restores_ownership() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let (receipt, head) = conflict_intent();
        let spent = format!("{}:0", "dd".repeat(32));
        let funding = format!("{}:1", "ee".repeat(32));
        assert!(
            store
                .reserve_intent(&receipt, &[spent.clone(), funding.clone()])
                .unwrap()
        );
        assert!(store.reserved_inputs_for_intent(&receipt.txid).is_err());
        store.mark_send_started(&receipt.txid).unwrap();
        assert_eq!(
            store.reserved_inputs_for_intent(&receipt.txid).unwrap(),
            vec![spent.clone(), funding.clone()]
        );
        assert!(
            store
                .mark_selected_conflict(&receipt.txid, &selected_conflict(&head))
                .is_err()
        );
        assert!(store.pending_summary().unwrap().1);

        store
            .mark_selected_conflict(&receipt.txid, &selected_conflict(&spent))
            .unwrap();
        assert_eq!(store.pending_summary().unwrap(), (BTreeSet::new(), false));
        assert_eq!(
            store.reserved_inputs_for_intent(&receipt.txid).unwrap(),
            vec![spent.clone(), funding.clone()]
        );
        assert_eq!(store.reserved_outpoints().unwrap(), [spent.clone()].into());
        store
            .apply_reorg(&["dd".repeat(32)].into_iter().collect(), &"ff".repeat(32))
            .unwrap();
        assert!(store.pending_summary().unwrap().1);
        assert_eq!(
            store.reserved_outpoints().unwrap(),
            [spent.clone(), funding.clone()].into()
        );
        assert_eq!(
            store.reserved_inputs_for_intent(&receipt.txid).unwrap(),
            vec![spent.clone(), funding.clone()]
        );
        let mut replacement = selected_conflict(&funding);
        replacement.accepting_block = "ab".repeat(32);
        store
            .mark_selected_conflict(&receipt.txid, &replacement)
            .unwrap();
        assert_eq!(store.pending_summary().unwrap(), (BTreeSet::new(), false));
        store
            .apply_reorg(&["ab".repeat(32)].into_iter().collect(), &"cd".repeat(32))
            .unwrap();
        assert_eq!(store.reserved_outpoints().unwrap(), [spent, funding].into());
    }

    #[test]
    fn proven_not_submitted_releases_inputs_but_preserves_one_shot_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.db");
        let (receipt, head) = conflict_intent();
        let input = format!("{}:0", "dd".repeat(32));
        {
            let mut store = Store::open(&path).unwrap();
            assert!(store.reserve_intent(&receipt, &[input.clone()]).unwrap());
            assert!(store.mark_not_submitted(&receipt.txid).is_err());
            store.mark_send_started(&receipt.txid).unwrap();
            store.mark_not_submitted(&receipt.txid).unwrap();
            assert!(store.pending_detail(&receipt.job_id).unwrap().is_empty());
            assert!(!store.has_unresolved().unwrap());
            assert!(store.reserved_outpoints().unwrap().is_empty());
            assert!(store.has_attempt_for_head(&receipt.job_id, &head).unwrap());
            assert!(
                store
                    .has_operation_attempt_for_head(&receipt.job_id, &head, "receipt")
                    .unwrap()
            );
            assert!(store.mark_not_submitted(&receipt.txid).is_err());
            assert!(store.reserve_intent(&receipt, &[input.clone()]).is_err());
        }
        let mut store = Store::open(&path).unwrap();
        assert!(store.has_attempt_for_head(&receipt.job_id, &head).unwrap());
        assert!(store.reserved_outpoints().unwrap().is_empty());
        let mut new_head = receipt.clone();
        new_head.txid = "33".repeat(32);
        new_head.head_outpoint = format!("{}:0", "ee".repeat(32));
        assert!(store.reserve_intent(&new_head, &[input]).unwrap());
    }

    #[test]
    fn not_submitted_tombstone_expires_only_after_continuous_closed_job_horizon() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let (receipt, head) = conflict_intent();
        let input = format!("{}:0", "dd".repeat(32));
        assert!(store.reserve_intent(&receipt, &[input.clone()]).unwrap());
        store.mark_send_started(&receipt.txid).unwrap();
        store.mark_not_submitted(&receipt.txid).unwrap();
        let open = [receipt.job_id.clone()].into_iter().collect();
        store.note_open_jobs(&open, 100, 10).unwrap();
        store.note_open_jobs(&BTreeSet::new(), 101, 10).unwrap();
        store.note_open_jobs(&open, 110, 10).unwrap();
        store.note_open_jobs(&BTreeSet::new(), 111, 10).unwrap();
        store.note_open_jobs(&BTreeSet::new(), 121, 10).unwrap();
        assert!(store.has_attempt_for_head(&receipt.job_id, &head).unwrap());
        assert!(store.reserve_intent(&receipt, &[input.clone()]).is_err());
        store.note_open_jobs(&BTreeSet::new(), 122, 10).unwrap();
        assert!(!store.has_attempt_for_head(&receipt.job_id, &head).unwrap());
        assert!(store.reserve_intent(&receipt, &[input]).unwrap());
    }

    #[test]
    fn selected_foreign_head_spend_keeps_attempt_and_reservation_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.db");
        let (intent, head) = conflict_intent();
        {
            let mut store = Store::open(&path).unwrap();
            assert!(store.reserve_intent(&intent, &[head.clone()]).unwrap());
            store.mark_send_started(&intent.txid).unwrap();
            assert!(store.pending_summary().unwrap().1);
            store
                .mark_selected_conflict(&intent.txid, &selected_conflict(&head))
                .unwrap();
        }
        let mut store = Store::open(&path).unwrap();
        assert_eq!(store.pending_summary().unwrap(), (BTreeSet::new(), false));
        assert!(store.pending_page(None, 1).unwrap().is_empty());
        assert!(!store.has_unresolved().unwrap());
        assert_eq!(
            store.pending_detail("job").unwrap()[0].status,
            "send_started"
        );
        assert!(store.reserved_outpoints().unwrap().contains(&head));
        assert!(store.has_attempt_for_head(&intent.job_id, &head).unwrap());
        assert!(
            !store
                .has_attempt_for_head(&intent.job_id, &format!("{}:1", "ee".repeat(32)))
                .unwrap()
        );
        assert!(store.mark_send_started(&intent.txid).is_err());
        assert!(store.cancel_prepared(&intent.txid).is_err());
    }

    #[test]
    fn pending_detail_keeps_observed_old_head_visible_for_replay_guard() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let (intent, head) = conflict_intent();
        assert!(store.reserve_intent(&intent, &[head.clone()]).unwrap());
        store.mark_send_started(&intent.txid).unwrap();
        let before = store.pending_detail("job").unwrap();
        assert_eq!(before.len(), 1);
        assert!(!before[0].selected_conflict_observed);
        store
            .mark_selected_conflict(&intent.txid, &selected_conflict(&head))
            .unwrap();
        let after = store.pending_detail("job").unwrap();
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].txid, intent.txid);
        assert_eq!(after[0].head_outpoint, head);
        assert_eq!(after[0].operation, "receipt");
        assert_eq!(after[0].status, "send_started");
        assert!(after[0].selected_conflict_observed);
    }

    #[test]
    fn conflict_scan_cursor_survives_restart_and_rewinds_if_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.db");
        let (intent, head) = conflict_intent();
        {
            let mut store = Store::open(&path).unwrap();
            assert!(store.reserve_intent(&intent, &[head]).unwrap());
            store.mark_send_started(&intent.txid).unwrap();
            assert_eq!(store.conflict_scan_cursor(&intent.txid).unwrap(), None);
            store
                .advance_conflict_scan(&intent.txid, None, &"ee".repeat(32))
                .unwrap();
        }
        let mut store = Store::open(&path).unwrap();
        assert_eq!(
            store.conflict_scan_cursor(&intent.txid).unwrap(),
            Some("ee".repeat(32))
        );
        assert!(
            store
                .advance_conflict_scan(&intent.txid, None, &"ff".repeat(32))
                .is_err()
        );
        assert_eq!(
            store.conflict_scan_cursor(&intent.txid).unwrap(),
            Some("ee".repeat(32))
        );
        store
            .apply_reorg(&["ee".repeat(32)].into_iter().collect(), &"ff".repeat(32))
            .unwrap();
        assert_eq!(store.conflict_scan_cursor(&intent.txid).unwrap(), None);
        assert_eq!(
            store.pending_page(None, 1).unwrap()[0].status,
            "send_started"
        );
    }

    #[test]
    fn shallow_or_unreserved_input_conflict_never_unlocks_job() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let (intent, head) = conflict_intent();
        assert!(
            store
                .reserve_intent(&intent, &[head.clone(), "other".into()])
                .unwrap()
        );
        store.mark_send_started(&intent.txid).unwrap();
        let mut proof = selected_conflict(&head);
        proof.spent_outpoint = "unreserved".into();
        assert!(store.mark_selected_conflict(&intent.txid, &proof).is_err());
        proof = selected_conflict(&head);
        proof.spender_txid = intent.txid.clone();
        assert!(store.mark_selected_conflict(&intent.txid, &proof).is_err());
        proof = selected_conflict(&head);
        proof.checked_blue_score -= 1;
        assert!(store.mark_selected_conflict(&intent.txid, &proof).is_err());
        assert!(store.pending_summary().unwrap().1);
        assert_eq!(store.pending_detail("job").unwrap().len(), 1);
    }

    #[test]
    fn reorg_of_conflict_accepting_block_restores_pending_gate() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let (intent, head) = conflict_intent();
        assert!(store.reserve_intent(&intent, &[head.clone()]).unwrap());
        store.mark_send_started(&intent.txid).unwrap();
        store
            .mark_selected_conflict(&intent.txid, &selected_conflict(&head))
            .unwrap();
        assert!(!store.pending_summary().unwrap().1);
        store
            .apply_reorg(&["dd".repeat(32)].into_iter().collect(), &"ee".repeat(32))
            .unwrap();
        assert!(store.pending_summary().unwrap().1);
        assert!(store.has_unresolved().unwrap());
        assert_eq!(
            store.pending_page(None, 1).unwrap()[0].intent.txid,
            intent.txid
        );
        assert!(!store.pending_detail("job").unwrap()[0].selected_conflict_observed);
        assert!(store.reserved_outpoints().unwrap().contains(&head));
    }

    #[test]
    fn observed_old_head_releases_stake_inputs_but_reorg_restores_their_logical_reservation() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let (old, old_head) = conflict_intent();
        let stake = format!("{}:0", "dd".repeat(32));
        let funding = format!("{}:1", "dd".repeat(32));
        let old_inputs = vec![old_head.clone(), stake.clone(), funding.clone()];
        assert!(store.reserve_intent(&old, &old_inputs).unwrap());
        store.mark_send_started(&old.txid).unwrap();
        store
            .mark_selected_conflict(&old.txid, &selected_conflict(&old_head))
            .unwrap();
        assert_eq!(
            store.reserved_outpoints().unwrap(),
            [old_head.clone()].into()
        );
        assert!(store.reserve_intent(&old, &old_inputs).unwrap());
        assert!(store.reserve_intent(&old, &[old_head.clone()]).is_err());

        let new_head = format!("{}:0", "ee".repeat(32));
        let mut next = old.clone();
        next.txid = "33".repeat(32);
        next.head_outpoint = new_head.clone();
        assert!(
            store
                .reserve_intent(&next, &[new_head.clone(), stake.clone()])
                .unwrap()
        );
        store
            .apply_reorg(&["dd".repeat(32)].into_iter().collect(), &"ff".repeat(32))
            .unwrap();
        assert!(store.pending_summary().unwrap().1);
        assert!(store.reserved_outpoints().unwrap().contains(&stake));
        store.cancel_prepared(&next.txid).unwrap();
        let logically_reserved = store.reserved_outpoints().unwrap();
        assert!(logically_reserved.contains(&old_head));
        assert!(logically_reserved.contains(&stake));
        assert!(logically_reserved.contains(&funding));
        let mut third = next.clone();
        third.txid = "44".repeat(32);
        assert!(!store.reserve_intent(&third, &[new_head, stake]).unwrap());
        assert_eq!(
            store.pending_page(None, 1).unwrap()[0].intent.txid,
            old.txid
        );
    }

    #[test]
    fn closed_job_observation_expires_after_observed_conflict_but_financial_row_remains() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let (intent, head) = conflict_intent();
        store
            .freeze(
                "job",
                &intent.node_key,
                &serde_json::json!({
                    "manifest_hash":"11".repeat(32),
                    "query_at":1,"collected_at":2,
                    "selected_source_index":0,"selected_value":"1"
                }),
            )
            .unwrap();
        assert!(store.reserve_intent(&intent, &[head.clone()]).unwrap());
        store.mark_send_started(&intent.txid).unwrap();
        store
            .mark_selected_conflict(&intent.txid, &selected_conflict(&head))
            .unwrap();
        store.note_open_jobs(&BTreeSet::new(), 100, 10).unwrap();
        store.note_open_jobs(&BTreeSet::new(), 111, 10).unwrap();
        assert!(store.frozen("job", &intent.node_key).unwrap().is_none());
        assert_eq!(store.pending_detail("job").unwrap().len(), 1);
        assert!(store.reserved_outpoints().unwrap().contains(&head));
    }

    #[test]
    fn exact_acceptance_replaces_old_conflict_marker_before_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let (intent, head) = conflict_intent();
        assert!(store.reserve_intent(&intent, &[head.clone()]).unwrap());
        store.mark_send_started(&intent.txid).unwrap();
        store
            .mark_selected_conflict(&intent.txid, &selected_conflict(&head))
            .unwrap();
        store
            .confirm(
                &intent.txid,
                &AcceptedProof {
                    accepting_block: "ee".repeat(32),
                    acceptance_daa_score: 300,
                    reward_sompi: 0,
                },
            )
            .unwrap();
        store
            .rollback_confirmation(&intent.txid, &"ee".repeat(32))
            .unwrap();
        assert!(store.pending_summary().unwrap().1);
        assert!(!store.pending_detail("job").unwrap()[0].selected_conflict_observed);
        assert!(store.reserved_outpoints().unwrap().contains(&head));
    }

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
