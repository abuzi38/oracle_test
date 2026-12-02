//! Accepted-chain reward state and durable unsigned claim intents.
//! A signed transaction is retained in the shared immutable wallet outbox.
use super::*;

impl Store {
    /// Resume committed automatic claims after a crash between freezing and the
    /// submitted marker. Manual prepared wallet operations remain operator-owned.
    /// Unknown sends retain their exact bytes and all input reservations.
    pub fn recoverable_wallet_transactions(&self) -> Result<Vec<Value>> {
        let mut rows = self.rows(
            "SELECT w.* FROM wallet_transactions w WHERE NOT EXISTS(SELECT 1 FROM fifty_receipts f WHERE f.txid=w.txid) AND NOT EXISTS(SELECT 1 FROM fifty_admissions f WHERE f.txid=w.txid) AND (w.status='submitted' OR (w.status='prepared' AND EXISTS(SELECT 1 FROM reward_attempts a JOIN reward_claims c ON c.txid=a.txid AND c.payment_id=a.payment_id AND c.node_key=a.node_key WHERE a.txid=w.txid AND a.payload=w.payload AND a.invalidated_by IS NULL AND c.status='frozen'))) ORDER BY w.txid",
            [],
        )?;
        for row in &mut rows {
            row["payload"] = serde_json::from_str(field(row, "payload")?)?;
        }
        Ok(rows)
    }

    pub fn prepared_transaction(&self, txid: &str) -> Result<Option<Value>> {
        crate::protocol::hex32(&json!(txid))?;
        let rows=self.rows("SELECT payload FROM reports WHERE txid=?1 UNION ALL SELECT payload FROM wallet_transactions WHERE txid=?1 UNION ALL SELECT payload FROM reward_attempts WHERE txid=?1",[txid])?;
        let mut found = None;
        for row in rows {
            let payload: Value = serde_json::from_str(field(&row, "payload")?)?;
            if let Some(previous) = &found {
                ensure!(
                    *previous == payload,
                    "conflicting immutable transaction payload"
                );
            } else {
                found = Some(payload);
            }
        }
        Ok(found)
    }

    pub fn read_reward_head(path: &Path, id: &str) -> Result<Option<Value>> {
        crate::protocol::hex32(&json!(id))?;
        let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        db.busy_timeout(Duration::from_secs(10))?;
        let cursor: Option<String> = db
            .query_row("SELECT value FROM metadata WHERE key='cursor'", [], |r| {
                r.get(0)
            })
            .optional()?;
        ensure!(
            cursor.is_some_and(|c| crate::protocol::hex32(&json!(c)).is_ok()),
            "reward scan cursor unavailable"
        );
        let raw: Option<String> = db
            .query_row(
                "SELECT head FROM reward_heads WHERE payment_id=?",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        raw.map(|s| Ok(serde_json::from_str(&s)?)).transpose()
    }

    /// Frozen stake continuations are durable discovery hints, never evidence
    /// of current availability. The RPC and canonical contract reconstruct them.
    pub fn stake_descriptors(&self) -> Result<Vec<Value>> {
        self.meta("stake_lineages")?
            .map(|raw| Ok(serde_json::from_str(&raw)?))
            .unwrap_or_else(|| Ok(Vec::new()))
    }
    pub(super) fn retain_stake_descriptor(&self, payload: &Value) -> Result<()> {
        self.retain_discovery_evidence(payload)?;
        let stake = &payload["stake_state"];
        if stake["protocol"] == 5 {
            return self.retain_v5_stake_descriptor(stake);
        }
        if stake["protocol"] != 4 {
            return Ok(());
        }
        let mut known: Vec<Value> = self
            .meta("stake_lineages")?
            .map(|raw| serde_json::from_str(&raw))
            .transpose()?
            .unwrap_or_default();
        let id = &stake["gate"]["utxoEntry"]["covenantId"];
        if let Some(previous) = known.iter_mut().find(|r| {
            r["gate"]["utxoEntry"]["covenantId"] == *id && r["birth_daa"] == stake["birth_daa"]
        }) {
            *previous = stake.clone();
        } else {
            known.push(stake.clone());
        }
        ensure!(
            known.len() <= self.limits["max_wallet_cells"] as usize,
            "stake lineage limit reached"
        );
        self.set_meta("stake_lineages", &canonical(&json!(known))?)
    }

    pub fn prepare_paid_report(
        &self,
        id: &str,
        round: i64,
        expected: &Value,
        prepared: &Value,
    ) -> Result<bool> {
        self.write(|| {
            let current = self
                .jobs()?
                .into_iter()
                .find(|j| j["job_id"] == id)
                .context("unknown paid job")?;
            ensure!(
                current["manifest"]["payment"].is_object()
                    && current["manifest"] == expected["manifest"]
                    && current["discovered_anchor"] == expected["discovered_anchor"]
                    && !current["discovered_anchor"].is_null(),
                "paid job changed before publication commit"
            );
            ensure!(
                prepared["reward_payment_id"] == id
                    && prepared["reward_answer"]["round"].as_i64() == Some(round),
                "paid answer identity differs"
            );
            let inserted = self.prepare_report(id, round, prepared)?;
            self.enqueue_reward_claim(
                id,
                field(prepared, "reward_node_key")?,
                &super::outbox::paid_claim_statement(prepared),
            )?;
            Ok(inserted)
        })
    }

    pub fn reward_heads(&self) -> Result<Vec<Value>> {
        self.rows("SELECT head FROM reward_heads ORDER BY payment_id", [])?
            .into_iter()
            .map(|r| Ok(serde_json::from_str(field(&r, "head")?)?))
            .collect()
    }
    pub fn reward_head(&self, id: &str) -> Result<Option<Value>> {
        self.rows("SELECT head FROM reward_heads WHERE payment_id=?", [id])?
            .first()
            .map(|r| Ok(serde_json::from_str(field(r, "head")?)?))
            .transpose()
    }
    /// Invoked inside the same transaction as the accepted scan cursor. Each update
    /// contains a fully verified previous/new snapshot, including the public paid set.
    pub(super) fn apply_reward_updates(&self, updates: &[Value]) -> Result<()> {
        for update in updates {
            let id = field(update, "payment_id")?;
            let txid = field(update, "txid")?;
            let anchor = field(update, "anchor")?;
            crate::protocol::hex32(&json!(id))?;
            crate::protocol::hex32(&json!(txid))?;
            crate::protocol::hex32(&json!(anchor))?;
            let previous = self.reward_head(id)?.unwrap_or(Value::Null);
            let replay = self.rows(
                "SELECT update_json FROM reward_events WHERE txid=? AND payment_id=?",
                params![txid, id],
            )?;
            let raw = canonical(update)?;
            if let Some(old) = replay.first() {
                ensure!(
                    old["update_json"] == raw,
                    "conflicting accepted reward replay"
                );
                continue;
            }
            ensure!(
                previous == update["previous"],
                "reward head moved during accepted scan"
            );
            ensure!(
                raw.len() as i64 <= self.limits["max_report_bytes"],
                "reward update exceeds byte limit"
            );
            let count: i64 = self
                .db
                .query_row("SELECT count(*) FROM reward_heads", [], |r| r.get(0))?;
            ensure!(
                !previous.is_null() || count < self.limits["max_jobs"],
                "reward head capacity reached"
            );
            self.db.execute(
                "INSERT INTO reward_events(payment_id,txid,anchor,update_json) VALUES(?,?,?,?)",
                params![id, txid, anchor, raw],
            )?;
            if !update["previous"].is_null() {
                let point = &update["previous"]["utxo"]["outpoint"];
                self.apply_reward_spends(&[json!({"input":point,"txid":txid,"anchor":anchor})])?;
            }
            self.replace_reward_head(id, &update["next"])?;
        }
        Ok(())
    }
    fn replace_reward_head(&self, id: &str, next: &Value) -> Result<()> {
        if next.is_null() {
            self.db
                .execute("DELETE FROM reward_heads WHERE payment_id=?", [id])?;
        } else {
            ensure!(next["payment_id"] == id, "reward identity changed");
            self.db.execute("INSERT INTO reward_heads VALUES(?,?) ON CONFLICT(payment_id) DO UPDATE SET head=excluded.head",params![id,canonical(next)?])?;
        }
        let paid = next["paid_keys"].as_array().cloned().unwrap_or_default();
        for row in self.reward_claims()? {
            if row["payment_id"] != id {
                continue;
            }
            let key = field(&row, "node_key")?;
            let is_paid = paid.iter().any(|v| v.as_str() == Some(key));
            // Frozen attempts survive a reorg unchanged. Reconciliation must prove
            // their chain disposition before a new signature may be prepared.
            let status = if is_paid {
                "paid"
            } else if row["txid"].is_string() {
                "frozen"
            } else {
                "pending"
            };
            self.db.execute(
                "UPDATE reward_claims SET status=? WHERE payment_id=? AND node_key=?",
                params![status, id, key],
            )?;
        }
        Ok(())
    }
    pub(super) fn rewind_rewards(&self, removed: &[String]) -> Result<()> {
        let removed = removed.iter().collect::<BTreeSet<_>>();
        let events = self.rows("SELECT rowid,* FROM reward_events ORDER BY rowid DESC", [])?;
        for event in events {
            if !removed.contains(&field(&event, "anchor")?.to_owned()) {
                continue;
            }
            let update: Value = serde_json::from_str(field(&event, "update_json")?)?;
            let id = field(&event, "payment_id")?;
            let current = self.reward_head(id)?.unwrap_or(Value::Null);
            ensure!(
                current == update["next"],
                "reward reorg lineage incomplete; retain cursor"
            );
            self.replace_reward_head(id, &update["previous"])?;
            self.db.execute(
                "DELETE FROM reward_events WHERE rowid=?",
                [integer(&event["rowid"])?],
            )?;
        }
        for anchor in &removed {
            self.db
                .execute("DELETE FROM reward_spends WHERE anchor=?", [*anchor])?;
        }
        self.reconcile_reward_attempts()?;
        Ok(())
    }
    pub fn reward_attempt_inputs(&self) -> Result<BTreeSet<(String, i64)>> {
        let mut points = BTreeSet::new();
        for row in self.rows("SELECT payload FROM reward_attempts", [])? {
            let payload: Value = serde_json::from_str(field(&row, "payload")?)?;
            for input in payload["inputs"].as_array().into_iter().flatten() {
                points.insert(point(input)?);
            }
        }
        Ok(points)
    }
    pub(super) fn apply_reward_spends(&self, spends: &[Value]) -> Result<()> {
        for spend in spends {
            let (tx, index) = point(&spend["input"])?;
            let spender = field(spend, "txid")?;
            let anchor = field(spend, "anchor")?;
            let old = self.rows(
                "SELECT spending_txid FROM reward_spends WHERE input_txid=? AND input_index=?",
                params![tx, index],
            )?;
            ensure!(
                old.first().is_none_or(|r| r["spending_txid"] == spender),
                "contradictory accepted reward input spend"
            );
            self.db.execute(
                "INSERT OR IGNORE INTO reward_spends VALUES(?,?,?,?)",
                params![tx, index, spender, anchor],
            )?;
        }
        Ok(())
    }
    pub(super) fn reconcile_reward_attempts(&self) -> Result<()> {
        for row in self.rows("SELECT * FROM reward_attempts ORDER BY txid", [])? {
            let txid = field(&row, "txid")?;
            let payload: Value = serde_json::from_str(field(&row, "payload")?)?;
            let mut conflict = None;
            for input in payload["inputs"].as_array().into_iter().flatten() {
                let (tx, index) = point(input)?;
                if let Some(spend)=self.rows("SELECT spending_txid,anchor FROM reward_spends WHERE input_txid=? AND input_index=?",params![tx,index])?.pop()
                    && spend["spending_txid"]!=txid {conflict=Some(spend);break;}
            }
            if let Some(spend) = conflict {
                self.db.execute(
                    "UPDATE reward_attempts SET invalidated_by=?,invalidated_anchor=? WHERE txid=?",
                    params![
                        field(&spend, "spending_txid")?,
                        field(&spend, "anchor")?,
                        txid
                    ],
                )?;
                self.db.execute("UPDATE wallet_transactions SET status='expired' WHERE txid=? AND status IN ('prepared','submitted')",[txid])?;
                self.db.execute("UPDATE reward_claims SET txid=NULL,status=CASE WHEN status='paid' THEN 'paid' ELSE 'pending' END WHERE txid=?",[txid])?;
            } else if !row["invalidated_by"].is_null() {
                let raw = field(&row, "payload")?;
                let old = self.rows(
                    "SELECT payload FROM wallet_transactions WHERE txid=?",
                    [txid],
                )?;
                ensure!(
                    old.first().is_none_or(|p| p["payload"] == raw),
                    "retained claim bytes changed"
                );
                self.db.execute("INSERT INTO wallet_transactions VALUES(?,?,'submitted') ON CONFLICT(txid) DO UPDATE SET status='submitted'",params![txid,raw])?;
                self.db.execute("UPDATE reward_attempts SET invalidated_by=NULL,invalidated_anchor=NULL WHERE txid=?",[txid])?;
                self.db.execute("UPDATE reward_claims SET status='frozen',txid=coalesce(txid,?) WHERE payment_id=? AND node_key=? AND status<>'paid'",params![txid,field(&row,"payment_id")?,field(&row,"node_key")?])?;
            }
        }
        Ok(())
    }
    /// Only discard history beyond the supported selected-chain recovery window.
    /// Latest heads remain checkpoints; uncertain signed attempts keep their proof.
    pub(super) fn prune_reward_history(&self) -> Result<()> {
        let ready: bool =
            self.db
                .query_row("SELECT EXISTS(SELECT 1 FROM scan_history)", [], |r| {
                    r.get(0)
                })?;
        if !ready || self.meta("reorg_baseline_ready")?.as_deref() != Some("1") {
            return Ok(());
        }
        self.db.execute(
            "DELETE FROM reward_events WHERE anchor NOT IN(SELECT anchor FROM scan_history)",
            [],
        )?;
        self.db.execute("DELETE FROM reward_attempts WHERE NOT EXISTS(SELECT 1 FROM wallet_transactions w WHERE w.txid=reward_attempts.txid AND w.status IN ('prepared','submitted')) AND ((invalidated_anchor IS NOT NULL AND invalidated_anchor NOT IN(SELECT anchor FROM scan_history)) OR EXISTS(SELECT 1 FROM reward_spends s WHERE s.spending_txid=reward_attempts.txid AND s.anchor NOT IN(SELECT anchor FROM scan_history)))",[])?;
        self.db.execute("DELETE FROM reward_spends WHERE anchor NOT IN(SELECT anchor FROM scan_history) AND NOT EXISTS(SELECT 1 FROM reward_attempts a WHERE a.invalidated_anchor=reward_spends.anchor)",[])?;
        self.db.execute("DELETE FROM reward_claims WHERE status='paid' AND NOT EXISTS(SELECT 1 FROM jobs j WHERE j.job_id=reward_claims.payment_id) AND NOT EXISTS(SELECT 1 FROM reward_attempts a WHERE a.payment_id=reward_claims.payment_id AND a.node_key=reward_claims.node_key)",[])?;
        for head in self.reward_heads()? {
            let Some(anchor) = head["closed_anchor"].as_str() else {
                continue;
            };
            let retained: bool = self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM scan_history WHERE anchor=?)",
                [anchor],
                |r| r.get(0),
            )?;
            if head["closed"] != true || retained {
                continue;
            }
            let id = field(&head, "payment_id")?;
            let uncertain: bool = self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM reward_attempts WHERE payment_id=?1) OR EXISTS(SELECT 1 FROM reports WHERE job_id=?1 AND status IN ('prepared','retry','submitted'))",
                [id],
                |r| r.get(0),
            )?;
            if uncertain {
                continue;
            }
            self.db
                .execute("DELETE FROM reward_claims WHERE payment_id=?", [id])?;
            self.db
                .execute("DELETE FROM reward_heads WHERE payment_id=?", [id])?;
        }
        Ok(())
    }
    pub fn reward_claims(&self) -> Result<Vec<Value>> {
        let mut rows = self.rows(
            "SELECT * FROM reward_claims ORDER BY payment_id,node_key",
            [],
        )?;
        for row in &mut rows {
            row["answer"] = serde_json::from_str(field(row, "answer")?)?;
        }
        Ok(rows)
    }
    /// Keep the first collected answer. Retrying a claim never repeats the HTTP call
    /// or changes an answer after an uncertain send.
    pub fn enqueue_reward_claim(
        &self,
        payment_id: &str,
        node_key: &str,
        answer: &Value,
    ) -> Result<bool> {
        crate::protocol::hex32(&json!(payment_id))?;
        crate::protocol::hex32(&json!(node_key))?;
        let raw = canonical(answer)?;
        ensure!(
            !raw.is_empty() && raw.len() <= 49152,
            "reward answer exceeds contract payload limit"
        );
        self.write(||{
            let head=self.reward_head(payment_id)?.context("unknown canonical payment genesis")?;
            ensure!(head["paid_keys"].as_array().is_some(),"public paid set unavailable");
            let paid=head["paid_keys"].as_array().unwrap().iter().any(|v|v.as_str()==Some(node_key));
            if self.rows("SELECT 1 AS found FROM reward_claims WHERE payment_id=? AND node_key=?",params![payment_id,node_key])?.is_empty() {
                let count:i64=self.db.query_row("SELECT count(*) FROM reward_claims",[],|r|r.get(0))?;
                ensure!(count<self.limits["max_reports"],"reward intent capacity reached");
            }
            Ok(self.db.execute("INSERT OR IGNORE INTO reward_claims(payment_id,node_key,answer,status) VALUES(?,?,?,?)",params![payment_id,node_key,raw,if paid {"paid"} else {"pending"}])?==1)
        })
    }
    /// Freeze into the existing input-reserving outbox and associate the intent in
    /// one SQLite transaction. An old signed attempt cannot be silently replaced.
    pub fn freeze_reward_claim(
        &self,
        payment_id: &str,
        node_key: &str,
        expected_head: &Value,
        prepared: &Value,
    ) -> Result<()> {
        self.write(|| {
            ensure!(
                self.reward_head(payment_id)?.as_ref() == Some(expected_head),
                "payment head changed before signing commit"
            );
            let row = self
                .rows(
                    "SELECT * FROM reward_claims WHERE payment_id=? AND node_key=?",
                    params![payment_id, node_key],
                )?
                .pop()
                .context("reward intent missing")?;
            ensure!(
                row["status"] == "pending",
                "reward intent already frozen or paid"
            );
            let txid = field(prepared, "txid")?;
            self.save_wallet_transaction(prepared, "prepared")?;
            let attempts: i64 =
                self.db
                    .query_row("SELECT count(*) FROM reward_attempts", [], |r| r.get(0))?;
            ensure!(
                attempts < self.limits["max_reports"],
                "retained reward attempt capacity reached"
            );
            self.db.execute(
                "INSERT INTO reward_attempts(txid,payment_id,node_key,payload) VALUES(?,?,?,?)",
                params![txid, payment_id, node_key, canonical(prepared)?],
            )?;
            self.db.execute(
                "UPDATE reward_claims SET status='frozen',txid=? WHERE payment_id=? AND node_key=?",
                params![txid, payment_id, node_key],
            )?;
            Ok(())
        })
    }
}
