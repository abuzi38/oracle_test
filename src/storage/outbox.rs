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
        let rows=self.rows("SELECT payload FROM reports WHERE status IN ('prepared','retry','submitted') UNION ALL SELECT payload FROM wallet_transactions WHERE status IN ('prepared','submitted')",[])?;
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
    pub fn wallet_transactions(&self, statuses: Option<&[&str]>) -> Result<Vec<Value>> {
        let allowed = ["prepared", "submitted", "confirmed", "expired"];
        let statuses = statuses.unwrap_or(&allowed);
        ensure!(
            statuses.iter().all(|s| allowed.contains(s)),
            "invalid wallet status"
        );
        let mut rows = self.rows("SELECT * FROM wallet_transactions ORDER BY txid", [])?;
        rows.retain(|r| statuses.contains(&r["status"].as_str().unwrap_or("")));
        for r in &mut rows {
            r["payload"] = serde_json::from_str(field(r, "payload")?)?;
        }
        Ok(rows)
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
    /// Refresh native acceptance observations of an automatic claim without
    /// changing any signed byte or operator-owned one-shot transaction.
    pub fn refresh_automatic_claim_observation(
        &self,
        expected: &Value,
        replacement: &Value,
    ) -> Result<()> {
        let old = &expected["payload"];
        ensure!(
            old["transaction"] == replacement["transaction"]
                && old["txid"] == replacement["txid"]
                && old["inputs"] == replacement["inputs"],
            "stake_repair_claim_signed_identity_changed"
        );
        let mut permitted = old.clone();
        let prior = old["input_utxos"]
            .as_array()
            .context("stake_repair_missing_inputs")?;
        let fresh = replacement["input_utxos"]
            .as_array()
            .context("stake_repair_missing_inputs")?;
        ensure!(
            prior.len() == fresh.len(),
            "stake_repair_input_count_changed"
        );
        for (index, proof) in fresh.iter().enumerate() {
            permitted["input_utxos"][index]["utxoEntry"]["blockDaaScore"] =
                proof["utxoEntry"]["blockDaaScore"].clone();
        }
        ensure!(
            permitted == *replacement,
            "stake_repair_claim_identity_changed"
        );
        crate::wallet::operator::validate_prepared(replacement)?;
        let raw = canonical(replacement)?;
        ensure!(
            raw.len() as i64 <= self.limits["max_report_bytes"],
            "stake_repair_payload_limit"
        );
        self.write(||{
            let txid=field(old,"txid")?;
            let mut row=self.rows("SELECT * FROM wallet_transactions WHERE txid=?",[txid])?.pop().context("stake_repair_claim_missing")?;
            row["payload"]=serde_json::from_str(field(&row,"payload")?)?;
            ensure!(row==*expected,"stake_repair_claim_changed");
            ensure!(self.wallet_delivery(txid)?.is_none(),"stake_repair_operator_one_shot");
            ensure!(["prepared","submitted"].contains(&field(&row,"status")?),"stake_repair_claim_finalized");
            let attempts=self.rows("SELECT a.payload FROM reward_attempts a JOIN reward_claims c ON c.txid=a.txid AND c.payment_id=a.payment_id AND c.node_key=a.node_key WHERE a.txid=? AND a.invalidated_by IS NULL AND c.status='frozen'",[txid])?;
            ensure!(attempts.len()==1 && field(&attempts[0],"payload")?==canonical(old)?,"stake_repair_claim_attempt_changed");
            let used:i64=self.db.query_row("SELECT (SELECT coalesce(sum(length(CAST(payload AS BLOB))),0) FROM reports)+(SELECT coalesce(sum(length(CAST(payload AS BLOB))),0) FROM wallet_transactions)",[],|row|row.get(0))?;
            ensure!(used-canonical(old)?.len() as i64+raw.len() as i64<=self.limits["max_outbox_bytes"],"stake_repair_outbox_limit");
            self.db.execute("UPDATE wallet_transactions SET payload=? WHERE txid=?",params![raw,txid])?;
            self.db.execute("UPDATE reward_attempts SET payload=? WHERE txid=?",params![raw,txid])?;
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
            for row in self.rows("SELECT txid,payload FROM wallet_transactions WHERE status IN ('prepared','submitted') UNION ALL SELECT txid,payload FROM reports WHERE status IN ('prepared','retry','submitted')",[])? {
                if row["txid"].as_str().is_some_and(|id|family.contains(id)) {continue;}
                let other:Value=serde_json::from_str(field(&row,"payload")?)?;
                for input in other["inputs"].as_array().into_iter().flatten() {
                    ensure!(!wanted.contains(&point(input)?),"replacement input is owned by another intent");
                }
            }
            self.db.execute("INSERT INTO wallet_transactions VALUES(?,?,'prepared')",params![txid,raw])?;
            self.db.execute("INSERT INTO wallet_deliveries(txid,status) VALUES(?,'prepared')",[txid])?;
            self.db.execute("INSERT INTO wallet_deliveries(txid,status,replacement_txid) VALUES(?,'replaced',?) ON CONFLICT(txid) DO UPDATE SET status='replaced',replacement_txid=excluded.replacement_txid",params![old_txid,txid])?;
            Ok(())
        })
    }
}

impl Store {
    /// Replace only a proved DAA observation of the same frozen financial inputs.
    /// The caller first authenticates fresh UTXOs and excludes acceptance/mempool.
    /// A signed claim prevents replacing the answer it commits to.
    pub fn repair_paid_report(
        &self,
        id: &str,
        round: i64,
        expected: &Value,
        replacement: &Value,
    ) -> Result<()> {
        self.replace_paid_report_observation(id, round, expected, replacement, false)
    }
    fn replace_paid_report_observation(
        &self,
        id: &str,
        round: i64,
        expected: &Value,
        replacement: &Value,
        accepted: bool,
    ) -> Result<()> {
        let old = &expected["payload"];
        let mut archived = old["daa_repair_history"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        ensure!(
            old.is_object() && replacement.is_object() && archived.iter().all(Value::is_object),
            "stake_repair_invalid_history"
        );
        let shallow = |value: &Value| {
            let mut value = value.clone();
            value
                .as_object_mut()
                .expect("prepared object")
                .remove("daa_repair_history");
            value
        };
        let known_archived = archived
            .iter()
            .any(|entry| shallow(entry) == shallow(replacement));
        ensure!(
            !accepted || known_archived,
            "stake_repair_unknown_accepted_variant"
        );
        let mut replacement = replacement.clone();
        replacement
            .as_object_mut()
            .expect("validated object")
            .remove("daa_repair_history");
        if old["txid"] != replacement["txid"] {
            archived.retain(|entry| entry["txid"] != replacement["txid"]);
            if !archived.iter().any(|entry| entry["txid"] == old["txid"]) {
                archived.push(shallow(old));
            }
            replacement["daa_repair_history"] = json!(archived);
        } else if !archived.is_empty() {
            replacement["daa_repair_history"] = json!(archived);
        }
        let replacement = &replacement;
        let before = crate::attested::ProofEnvelope::decode(&hex::decode(field(
            &old["transaction"],
            "payload",
        )?)?)?;
        let after = crate::attested::ProofEnvelope::decode(&hex::decode(field(
            &replacement["transaction"],
            "payload",
        )?)?)?;
        ensure!(
            before.answer == after.answer
                && before.stake.amount_atoms == after.stake.amount_atoms
                && before.stake.origin_author == after.stake.origin_author
                && before.stake.stake_id == after.stake.stake_id
                && before.stake.token == after.stake.token
                && before.stake.gate_input == after.stake.gate_input
                && before.stake.token_input == after.stake.token_input
                && before.stake.gate_birth_daa == after.stake.gate_birth_daa,
            "stake_repair_statement_changed"
        );
        ensure!(
            before.stake.origin_daa == after.stake.origin_daa || before.stake.gate_birth_daa == 0,
            "stake_repair_carried_birth_changed"
        );
        ensure!(
            old["inputs"] == replacement["inputs"]
                && old["reward_answer"] == replacement["reward_answer"]
                && old["reward_node_key"] == replacement["reward_node_key"]
                && old["reward_payment_id"] == replacement["reward_payment_id"],
            "stake_repair_financial_identity_changed"
        );
        let old_proofs = old["input_utxos"]
            .as_array()
            .context("stake_repair_missing_inputs")?;
        let new_proofs = replacement["input_utxos"]
            .as_array()
            .context("stake_repair_missing_inputs")?;
        ensure!(
            old_proofs.len() == new_proofs.len(),
            "stake_repair_input_count_changed"
        );
        let mut changed = false;
        for (old, new) in old_proofs.iter().zip(new_proofs) {
            let mut observed = old.clone();
            observed["utxoEntry"]["blockDaaScore"] = new["utxoEntry"]["blockDaaScore"].clone();
            ensure!(observed == *new, "stake_repair_input_identity_changed");
            changed |= old["utxoEntry"]["blockDaaScore"] != new["utxoEntry"]["blockDaaScore"];
        }
        ensure!(changed, "stake_repair_no_daa_change");
        if before.stake.origin_daa == after.stake.origin_daa {
            ensure!(
                old["transaction"] == replacement["transaction"]
                    && old["txid"] == replacement["txid"],
                "stake_repair_unnecessary_resign"
            );
        } else {
            ensure!(
                before.stake.gate_birth_daa == 0
                    && after.stake.origin_daa
                        == crate::config::uint(&new_proofs[0]["utxoEntry"]["blockDaaScore"])?
                    && after.stake.origin_daa
                        == crate::config::uint(&new_proofs[1]["utxoEntry"]["blockDaaScore"])?,
                "stake_repair_initial_birth_not_native"
            );
        }
        crate::wallet::operator::validate_prepared(replacement)?;
        let raw = canonical(replacement)?;
        ensure!(
            raw.len() as i64 <= self.limits["max_report_bytes"],
            "stake_repair_payload_limit"
        );
        self.write(||{
            let current=self.get_report(id,round)?.context("stake_repair_report_missing")?;
            ensure!(current==*expected,"stake_repair_report_changed");
            ensure!(accepted || ["prepared","retry","submitted"].contains(&field(&current,"status")?),"stake_repair_report_finalized");
            let key=field(old,"reward_node_key")?;ensure!(old["reward_payment_id"]==id,"stake_repair_payment_changed");
            let claim=self.rows("SELECT * FROM reward_claims WHERE payment_id=? AND node_key=?",params![id,key])?.pop().context("stake_repair_claim_missing")?;
            let pending=claim["status"]=="pending" && claim["txid"].is_null();
            if !accepted {
                ensure!(pending,"stake_repair_deferred_claim_frozen");
                ensure!(self.rows("SELECT txid FROM reward_attempts WHERE payment_id=? AND node_key=? LIMIT 1",params![id,key])?.is_empty(),"stake_repair_deferred_claim_attempt_exists");
            }
            let used:i64=self.db.query_row("SELECT (SELECT coalesce(sum(length(CAST(payload AS BLOB))),0) FROM reports)+(SELECT coalesce(sum(length(CAST(payload AS BLOB))),0) FROM wallet_transactions)",[],|row|row.get(0))?;
            ensure!(used-canonical(old)?.len() as i64+raw.len() as i64<=self.limits["max_outbox_bytes"],"stake_repair_outbox_limit");
            let statement=canonical(&paid_claim_statement(replacement))?;
            ensure!(statement.len()<=49152,"stake_repair_claim_statement_limit");
            let status=if accepted{"confirmed"}else if current["txid"]==replacement["txid"]{field(&current,"status")?}else{"prepared"};
            self.db.execute("UPDATE reports SET payload=?,txid=?,status=?,last_error=NULL WHERE job_id=? AND round_index=?",params![raw,field(replacement,"txid")?,status,id,round])?;
            if pending {
                self.db.execute("UPDATE reward_claims SET answer=? WHERE payment_id=? AND node_key=? AND status='pending' AND txid IS NULL",params![statement,id,key])?;
            } else if accepted {
                crate::logging::event("stake_repair_accepted_variant_claim_dependency_changed");
            }
            self.retain_stake_descriptor(replacement)?;Ok(())
        })
    }
}
impl Store {
    /// A canonical accepted scan may recover an earlier exclusive-input variant.
    /// Unknown transactions never enter this path; the immutable local history
    /// must contain exactly the transaction being adopted.
    pub fn check_paid_report_repair(&self, id: &str, node: &str) -> Result<()> {
        let claim = self
            .rows(
                "SELECT status,txid FROM reward_claims WHERE payment_id=? AND node_key=?",
                params![id, node],
            )?
            .pop()
            .context("stake_repair_claim_missing")?;
        ensure!(
            claim["status"] == "pending" && claim["txid"].is_null(),
            "stake_repair_deferred_claim_frozen"
        );
        ensure!(
            self.rows(
                "SELECT txid FROM reward_attempts WHERE payment_id=? AND node_key=? LIMIT 1",
                params![id, node]
            )?
            .is_empty(),
            "stake_repair_deferred_claim_attempt_exists"
        );
        Ok(())
    }
    pub fn adopt_accepted_report_variants(&self, accepted: &BTreeSet<String>) -> Result<()> {
        for row in self.reports("")? {
            let known = row["payload"]["daa_repair_history"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            let variants = known
                .iter()
                .filter(|p| p["txid"].as_str().is_some_and(|id| accepted.contains(id)))
                .collect::<Vec<_>>();
            ensure!(
                variants.len() <= 1
                    && (variants.is_empty() || !accepted.contains(field(&row["payload"], "txid")?)),
                "stake_repair_conflicting_accepted_view"
            );
            if let Some(variant) = variants.first() {
                self.replace_paid_report_observation(
                    field(&row, "job_id")?,
                    integer(&row["round_index"])?,
                    &row,
                    variant,
                    true,
                )?;
            }
        }
        Ok(())
    }
}

pub(super) fn paid_claim_statement(prepared: &Value) -> Value {
    json!({"answer":prepared["reward_answer"],"payload_hex":prepared["transaction"]["payload"],"envelope":prepared["envelope"],"receipt":{"outpoint":{"transactionId":prepared["txid"],"index":2},"utxoEntry":{"amount":prepared["transaction"]["outputs"][2]["amount"],"scriptPublicKey":prepared["transaction"]["outputs"][2]["scriptPublicKey"],"isCoinbase":false,"covenantId":prepared["transaction"]["outputs"][2]["covenant"]["covenantId"]}}})
}
