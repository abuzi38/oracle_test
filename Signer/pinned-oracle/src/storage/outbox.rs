//! Immutable report and wallet outboxes share atomic input reservations.
use super::*;
impl Store {
    pub(super) fn reports(&self, condition: &str) -> Result<Vec<Value>> {
        let mut rows = self.rows(
            &format!("SELECT * FROM reports {condition} ORDER BY job_id,round_index"),
            [],
        )?;
        for row in &mut rows {
            row["payload"] = serde_json::from_str(field(row, "payload")?)?;
        }
        Ok(rows)
    }
    pub fn get_report(&self, id: &str, round: i64) -> Result<Option<Value>> {
        let mut rows = self.rows(
            "SELECT * FROM reports WHERE job_id=? AND round_index=?",
            params![id, round],
        )?;
        if let Some(r) = rows.first_mut() {
            r["payload"] = serde_json::from_str(field(r, "payload")?)?;
        }
        Ok(rows.pop())
    }
    pub fn pending_reports(&self) -> Result<Vec<Value>> {
        self.reports("WHERE status IN ('prepared','retry')")
    }
    pub fn submitted_reports(&self) -> Result<Vec<Value>> {
        self.reports("WHERE status='submitted'")
    }
    pub fn prepare_report(&self, id: &str, round: i64, payload: &Value) -> Result<bool> {
        ensure!(round >= 0, "negative round");
        let raw = canonical(payload)?;
        ensure!(
            raw.len() as i64 <= self.limits["max_report_bytes"],
            "report payload limit reached"
        );
        self.write(|| {
            if self.get_report(id, round)?.is_none() {
                self.capacity("reports", "max_reports", Some(&raw), "max_outbox_bytes")?;
                self.check_inputs(payload)?;
            }
            let job = self.rows("SELECT manifest FROM jobs WHERE job_id=?", [id])?;
            let job = job.first().context("unknown job")?;
            let manifest: Value = serde_json::from_str(field(job, "manifest")?)?;
            let time = &manifest["time"];
            let scheduled = integer(&time["step"])?
                .checked_mul(round)
                .and_then(|offset| offset.checked_add(time["start"].as_i64()?))
                .context("round overflow")?;
            ensure!(scheduled < integer(&time["end"])?, "round outside job schedule");
            let inserted = self.db.execute(
                "INSERT OR IGNORE INTO reports(job_id,round_index,payload,status,txid) VALUES(?,?,?,'prepared',?)",
                params![id, round, raw, payload["txid"].as_str()],
            )?;
            ensure!(self.get_report(id, round)?.unwrap()["payload"] == *payload, "report payload is already frozen");
            self.retain_stake_descriptor(payload)?;
            Ok(inserted == 1)
        })
    }
    pub fn mark_submitted(&self, id: &str, round: i64, txid: &str) -> Result<()> {
        text(txid, "transaction id")?;
        self.write(|| {
            let report = self.get_report(id, round)?.context("unknown report")?;
            ensure!(report["txid"].is_null() || report["txid"] == txid, "conflicting transaction identity");
            let status = field(&report, "status")?;
            if status == "submitted" || status == "confirmed" {
                return Ok(());
            }
            ensure!(status != "expired", "expired report cannot be submitted");
            self.db.execute(
                "UPDATE reports SET status='submitted',txid=?,attempts=attempts+1,last_error=NULL WHERE job_id=? AND round_index=?",
                params![txid, id, round],
            )?;
            Ok(())
        })
    }
    pub fn mark_confirmed(&self, id: &str, round: i64) -> Result<()> {
        self.report_transition(id,round,"UPDATE reports SET status='confirmed',last_error=NULL WHERE job_id=? AND round_index=? AND status IN ('submitted','confirmed')")
    }
    pub fn mark_expired(&self, id: &str, round: i64) -> Result<()> {
        self.report_transition(id,round,"UPDATE reports SET status='expired' WHERE job_id=? AND round_index=? AND status IN ('prepared','retry','expired')")
    }
    fn report_transition(&self, id: &str, round: i64, sql: &str) -> Result<()> {
        self.write(|| {
            ensure!(
                self.db.execute(sql, params![id, round])? == 1,
                "unsafe report transition"
            );
            Ok(())
        })
    }
    pub fn mark_retry(&self, id: &str, round: i64, error: &str) -> Result<()> {
        text(error, "error")?;
        self.write(|| {
            let changed = self.db.execute(
                "UPDATE reports SET status='retry',attempts=attempts+1,last_error=? WHERE job_id=? AND round_index=? AND status IN ('prepared','retry')",
                params![error, id, round],
            )?;
            ensure!(changed == 1, "only unsubmitted reports can retry");
            Ok(())
        })
    }
    pub fn reserved_inputs(&self) -> Result<BTreeSet<(String, i64)>> {
        let rows=self.rows(concat!(
"SELECT payload FROM reports WHERE status IN ('prepared','retry','submitted') UNION ALL SELECT payload FROM ",
"wallet_transactions WHERE status IN ('prepared','submitted')"
),[])?;
        let mut points = BTreeSet::new();
        for row in rows {
            let p: Value = serde_json::from_str(field(&row, "payload")?)?;
            for p in p["inputs"].as_array().into_iter().flatten() {
                points.insert(point(p)?);
            }
        }
        Ok(points)
    }
    pub(super) fn check_inputs(&self, payload: &Value) -> Result<()> {
        let occupied = self.reserved_inputs()?;
        let mut own = BTreeSet::new();
        for p in payload["inputs"].as_array().into_iter().flatten() {
            let p = point(p)?;
            ensure!(
                !occupied.contains(&p) && own.insert(p),
                "funding input already reserved or duplicated"
            );
        }
        Ok(())
    }
    pub fn save_wallet_transaction(&self, payload: &Value, status: &str) -> Result<bool> {
        ensure!(
            status == "prepared" || status == "submitted",
            "invalid initial wallet status"
        );
        let txid = text(field(payload, "txid")?, "wallet transaction id")?;
        let raw = canonical(payload)?;
        ensure!(
            raw.len() as i64 <= self.limits["max_report_bytes"],
            "wallet transaction payload too large"
        );
        self.write(|| {
            let previous = self.rows(
                "SELECT payload FROM wallet_transactions WHERE txid=?",
                [txid],
            )?;
            if let Some(p) = previous.first() {
                ensure!(p["payload"] == raw, "wallet transaction identity changed");
                return Ok(false);
            }
            self.capacity(
                "wallet_transactions",
                "max_reports",
                Some(&raw),
                "max_outbox_bytes",
            )?;
            self.check_inputs(payload)?;
            self.db.execute(
                "INSERT INTO wallet_transactions VALUES(?,?,?)",
                params![txid, raw, status],
            )?;
            self.retain_stake_descriptor(payload)?;
            Ok(true)
        })
    }
    /// Only a proven unsent Fifty cancellation may be prepared again following
    /// a closure reorg. Generic expired/conflicting sends remain immutable.
    pub(super) fn save_fifty_prepared(&self, job: &str, payload: &Value) -> Result<bool> {
        self.write(|| {
            ensure!(self.fifty_job_execution_state(job)? == "ready", "Fifty job stopped before prepare");
            let txid=field(payload,"txid")?;
            let old=self.rows("SELECT payload,status FROM wallet_transactions WHERE txid=?",[txid])?;
            let canceled:bool=self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM wallet_deliveries WHERE txid=?1 AND status='prepared'
                 AND reason='fifty_job_stopped_unsent') AND NOT EXISTS(SELECT 1 FROM fifty_conflicts WHERE txid=?1)",
                [txid],|r|r.get(0))?;
            if old.first().is_some_and(|row|row["status"]=="expired") && canceled {
                ensure!(old[0]["payload"]==canonical(payload)?, "wallet transaction identity changed");
                let linked:bool=self.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM fifty_receipts WHERE txid=?1 AND job_id=?2)
                     OR EXISTS(SELECT 1 FROM fifty_admissions WHERE txid=?1 AND job_id=?2)",
                    params![txid,job],|r|r.get(0))?;
                ensure!(linked,"canceled intent belongs to another job");
                self.check_inputs(payload)?;
                self.db.execute("UPDATE wallet_transactions SET status='prepared' WHERE txid=? AND status='expired'",[txid])?;
                self.db.execute("UPDATE wallet_deliveries SET reason=NULL WHERE txid=? AND status='prepared'",[txid])?;
                return Ok(true);
            }
            self.save_wallet_transaction(payload,"prepared")
        })
    }
    pub fn wallet_transactions(&self, statuses: Option<&[&str]>) -> Result<Vec<Value>> {
        let allowed = ["prepared", "submitted", "confirmed", "expired"];
        let statuses = statuses.unwrap_or(&allowed);
        ensure!(
            statuses.iter().all(|s| allowed.contains(s)),
            "invalid wallet status"
        );
        if statuses.is_empty() {
            return Ok(vec![]);
        }
        let slots = vec!["?"; statuses.len()].join(",");
        let mut rows = self.rows(
            &format!("SELECT * FROM wallet_transactions WHERE status IN ({slots}) ORDER BY txid"),
            rusqlite::params_from_iter(statuses.iter()),
        )?;
        for r in &mut rows {
            r["payload"] = serde_json::from_str(field(r, "payload")?)?;
        }
        Ok(rows)
    }
    pub(crate) fn wallet_v5_stake_hints(&self) -> Result<Vec<Value>> {
        let statuses = ["prepared", "submitted", "confirmed", "expired"];
        let mut statement = self.db.prepare_cached(
            "SELECT * FROM wallet_transactions WHERE status IN (?,?,?,?) ORDER BY txid",
        )?;
        let names = statement
            .column_names()
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let mut rows = statement.query(rusqlite::params_from_iter(statuses.iter()))?;
        let mut hints = Vec::new();
        let mut first_payload_error = None;
        // Parsing under one read snapshot may delay WAL checkpoints. The cursor
        // drops before any caller performs canonical or RPC checks.
        while let Some(row) = rows.next()? {
            let row = sql_row_value(row, &names)?;
            // The full-history reader converts every SQL row before parsing
            // payloads. Later SQL errors must still outrank the first JSON error.
            if first_payload_error.is_some() {
                continue;
            }
            match field(&row, "payload")
                .and_then(|raw| serde_json::from_str::<Value>(raw).map_err(Into::into))
            {
                Ok(payload) => {
                    let state = &payload["stake_state"];
                    if state["protocol"] == 5 {
                        hints.push(state.clone());
                    }
                }
                Err(error) => {
                    first_payload_error = Some(error);
                    hints.clear();
                }
            }
        }
        if let Some(error) = first_payload_error {
            return Err(error);
        }
        Ok(hints)
    }
    pub fn wallet_transaction(&self, txid: &str) -> Result<Option<Value>> {
        let mut rows = self.rows("SELECT * FROM wallet_transactions WHERE txid=?", [txid])?;
        let Some(mut row) = rows.pop() else {
            return Ok(None);
        };
        row["payload"] = serde_json::from_str(field(&row, "payload")?)?;
        Ok(Some(row))
    }
    pub fn mark_wallet_transaction(&self, txid: &str, status: &str) -> Result<()> {
        let allowed = match status {
            "submitted" => ["prepared", "submitted"],
            "confirmed" => ["submitted", "confirmed"],
            "expired" => ["prepared", "expired"],
            _ => bail!("invalid wallet transition"),
        };
        self.write(|| {
            let old: String = self.db.query_row(
                "SELECT status FROM wallet_transactions WHERE txid=?",
                [txid],
                |r| r.get(0),
            )?;
            ensure!(allowed.contains(&old.as_str()), "unsafe wallet transition");
            if old == status {
                return Ok(());
            }
            self.db.execute(
                "UPDATE wallet_transactions SET status=? WHERE txid=?",
                params![status, txid],
            )?;
            Ok(())
        })
    }
    /// Persistent one-shot ownership survives a crash before/after the RPC call.
    pub fn wallet_delivery(&self, txid: &str) -> Result<Option<Value>> {
        Ok(self
            .rows("SELECT * FROM wallet_deliveries WHERE txid=?", [txid])?
            .pop())
    }
    pub fn begin_wallet_submission(&self, txid: &str) -> Result<()> {
        self.write(|| {
            ensure!(self.wallet_delivery(txid)?.is_none_or(|row|row["status"]!="replaced"),"transaction has been explicitly replaced");
            self.mark_wallet_transaction(txid,"submitted")?;
            self.db.execute("INSERT INTO wallet_deliveries(txid,status) VALUES(?,'sending') ON CONFLICT(txid) DO UPDATE SET status='sending',reason=NULL",[txid])?;
            Ok(())
        })
    }
    pub fn record_wallet_delivery(
        &self,
        txid: &str,
        status: &str,
        reason: Option<&str>,
    ) -> Result<()> {
        ensure!(
            ["accepted", "rejected", "unknown", "confirmed"].contains(&status),
            "invalid operator delivery status"
        );
        ensure!(
            reason.is_none_or(|reason| reason.len() <= 16384),
            "operator rejection reason exceeds limit"
        );
        self.write(|| {
            ensure!(self.db.execute("UPDATE wallet_deliveries SET status=?,reason=? WHERE txid=? AND status<>'replaced'",params![status,reason,txid])?==1,"operator delivery owner missing or replaced");
            Ok(())
        })
    }
    /// Every old signature stays archived and reserved; the new signature conflicts
    /// on the same complete input set, so both versions can never pay independently.
    pub fn save_wallet_replacement(&self, old_txid: &str, payload: &Value) -> Result<()> {
        let old = self
            .wallet_transactions(None)?
            .into_iter()
            .find(|row| row["txid"] == old_txid)
            .context("replacement predecessor missing")?;
        crate::wallet::submission::validate_replacement(&old["payload"], payload)?;
        let txid = field(payload, "txid")?;
        let raw = canonical(payload)?;
        ensure!(
            raw.len() as i64 <= self.limits["max_report_bytes"],
            "replacement payload exceeds byte limit"
        );
        self.write(|| {
            let current=self.rows("SELECT payload,status FROM wallet_transactions WHERE txid=?",[old_txid])?.pop().context("replacement predecessor missing")?;
            ensure!(current["payload"]==canonical(&old["payload"])? && (current["status"]=="prepared" || current["status"]=="submitted"),"replacement predecessor changed or confirmed");
            ensure!(self.wallet_delivery(old_txid)?.is_none_or(|row|row["status"]!="replaced"),"predecessor already has a replacement");
            ensure!(self.rows("SELECT txid FROM wallet_transactions WHERE txid=?",[txid])?.is_empty(),"replacement transaction already exists");
            self.capacity("wallet_transactions","max_reports",Some(&raw),"max_outbox_bytes")?;
            // Only predecessors in this explicit replacement chain may share inputs.
            let mut family=BTreeSet::from([old_txid.to_owned()]);
            loop {
                let mut changed=false;
                for row in self.rows("SELECT txid,replacement_txid FROM wallet_deliveries WHERE status='replaced'",[])? {
                    if family.contains(field(&row,"replacement_txid")?) { changed|=family.insert(field(&row,"txid")?.to_owned()); }
                }
                if !changed {break;}
            }
            let wanted=payload["inputs"].as_array().context("replacement inputs missing")?.iter().map(point).collect::<Result<BTreeSet<_>>>()?;
            for row in self.rows(concat!(
"SELECT txid,payload FROM wallet_transactions WHERE status IN ('prepared','submitted') UNION ALL SELECT ",
"txid,payload FROM reports WHERE status IN ('prepared','retry','submitted')"
),[])? {
                if row["txid"].as_str().is_some_and(|id|family.contains(id)) {continue;}
                let other:Value=serde_json::from_str(field(&row,"payload")?)?;
                for input in other["inputs"].as_array().into_iter().flatten() {
                    ensure!(!wanted.contains(&point(input)?),"replacement input is owned by another intent");
                }
            }
            self.db.execute("INSERT INTO wallet_transactions VALUES(?,?,'prepared')",params![txid,raw])?;
            self.db.execute("INSERT INTO wallet_deliveries(txid,status) VALUES(?,'prepared')",[txid])?;
            self.db.execute(concat!(
"INSERT INTO wallet_deliveries(txid,status,replacement_txid) VALUES(?,'replaced',?) ON CONFLICT(txid) DO UPDATE",
" SET status='replaced',replacement_txid=excluded.replacement_txid"
),params![old_txid,txid])?;
            Ok(())
        })
    }
}
