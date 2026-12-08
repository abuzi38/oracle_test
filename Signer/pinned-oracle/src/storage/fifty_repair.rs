//! First-birth repair retains every signed variant and the identical reservation set.
use super::*;
impl Store {
    pub fn fifty_archived_transaction(&self, id: &str) -> Result<Option<Value>> {
        let current: Option<String> = self
            .db
            .query_row(
                "SELECT payload FROM wallet_transactions WHERE txid=?",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        let raw = if current.is_some() {
            current
        } else {
            self.db
                .query_row(
                    "SELECT payload FROM fifty_variants WHERE txid=?",
                    [id],
                    |r| r.get(0),
                )
                .optional()?
        };
        raw.map(|raw| Ok(serde_json::from_str(&raw)?)).transpose()
    }
    fn current_fifty_attempt(&self, expected: &Value) -> Result<Value> {
        ensure!(
            self.fifty_payload_supported(&expected["payload"]),
            "unsupported legacy Fifty repair; preserve journal and reservations"
        );
        // The old JSON equality search found nothing for a nonstring txid. Preserve
        // its missing error rather than introducing a field/type/hex validation.
        let txid = expected["txid"]
            .as_str()
            .context("fifty_repair_attempt_missing")?;
        let mut current = self
            .rows(
                "SELECT w.*, coalesce(r.job_id,a.job_id) AS job_id FROM wallet_transactions w \
                 LEFT JOIN fifty_receipts r ON r.txid=w.txid \
                 LEFT JOIN fifty_admissions a ON a.txid=w.txid \
                 WHERE w.txid=?1 AND (r.txid IS NOT NULL OR a.txid IS NOT NULL)",
                [txid],
            )?
            .into_iter()
            .next()
            .context("fifty_repair_attempt_missing")?;
        current["payload"] = serde_json::from_str(field(&current, "payload")?)?;
        ensure!(current == *expected, "fifty_repair_attempt_changed");
        ensure!(
            matches!(current["status"].as_str(), Some("prepared" | "submitted")),
            "fifty_repair_attempt_finalized"
        );
        Ok(current)
    }
    pub fn refresh_fifty_observation(&self, expected: &Value, replacement: &Value) -> Result<()> {
        let prior = &expected["payload"];
        let mut allowed = prior.clone();
        let old = prior["input_utxos"]
            .as_array()
            .context("fifty_repair_proofs_missing")?;
        let new = replacement["input_utxos"]
            .as_array()
            .context("fifty_repair_proofs_missing")?;
        ensure!(old.len() == new.len(), "fifty_repair_input_count_changed");
        for (i, p) in new.iter().enumerate() {
            allowed["input_utxos"][i]["utxoEntry"]["blockDaaScore"] =
                p["utxoEntry"]["blockDaaScore"].clone();
        }
        ensure!(
            allowed == *replacement,
            "fifty_repair_signed_identity_changed"
        );
        crate::wallet::operator::validate_prepared(replacement)?;
        let raw = canonical(replacement)?;
        ensure!(
            raw.len() as i64 <= self.limits["max_report_bytes"],
            "fifty_repair_payload_limit"
        );
        self.write(|| {
            self.current_fifty_attempt(expected)?;
            let usage:i64=self.db.query_row(concat!(
"SELECT (SELECT coalesce(sum(length(CAST(payload AS BLOB))),0) FROM fifty_variants)+(SELECT ",
"coalesce(sum(length(CAST(payload AS BLOB))),0) FROM wallet_transactions)+(SELECT ",
"coalesce(sum(length(CAST(payload AS BLOB))),0) FROM reports)"
),[],|r|r.get(0))?;
            ensure!(
                usage - canonical(prior)?.len() as i64 + raw.len() as i64
                    <= self.limits["max_outbox_bytes"],
                "fifty_repair_observation_limit"
            );
            self.db.execute(
                "UPDATE wallet_transactions SET payload=? WHERE txid=?",
                params![raw, field(prior, "txid")?],
            )?;
            Ok(())
        })
    }
    pub fn repair_fifty_attempt(&self, expected: &Value, replacement: &Value) -> Result<()> {
        use crate::fifty::ReceiptRequest;
        let old = &expected["payload"];
        if !old["fifty_activation_request"].is_null() {
            let before: crate::fifty::ActivationRequest =
                serde_json::from_value(old["fifty_activation_request"].clone())?;
            let after: crate::fifty::ActivationRequest =
                serde_json::from_value(replacement["fifty_activation_request"].clone())?;
            ensure!(
                before.consumer.is_none() && after.consumer.is_none(),
                "fifty_repair_wallet_activation_only"
            );
            let mut permitted = before.clone();
            permitted.job.utxo.block_daa_score = after.job.utxo.block_daa_score;
            permitted.pledge.utxo.block_daa_score = after.pledge.utxo.block_daa_score;
            permitted.token.utxo.block_daa_score = after.token.utxo.block_daa_score;
            permitted.funding.utxo.block_daa_score = after.funding.utxo.block_daa_score;
            ensure!(
                serde_json::to_value(permitted)? == serde_json::to_value(&after)?,
                "fifty_repair_activation_identity_changed"
            );
            ensure!(
                after.job.utxo.block_daa_score > 0
                    && after.job.utxo.block_daa_score == after.pledge.utxo.block_daa_score
                    && after.job.utxo.block_daa_score == after.token.utxo.block_daa_score
                    && after.job.utxo.block_daa_score != before.job.utxo.block_daa_score,
                "fifty_repair_activation_birth_differs"
            );
            crate::fifty::adapter_for_cell(&after.job)?
                .validate_job_origin(&after.job, &after.job_origin)?;
        } else {
            let before: ReceiptRequest =
                serde_json::from_value(old["fifty_receipt_request"].clone())
                    .context("fifty_repair_request_missing")?;
            let after: ReceiptRequest =
                serde_json::from_value(replacement["fifty_receipt_request"].clone())
                    .context("fifty_repair_request_missing")?;
            ensure!(
                old["fifty_origin"]["gate_birth_daa"] == 0
                    && replacement["fifty_origin"]["gate_birth_daa"] == 0,
                "fifty_repair_noninitial_gate"
            );
            ensure!(
                before.job.id()? == after.job.id()?
                    && before.job_origin == after.job_origin
                    && before.stake_origin == after.stake_origin
                    && before.value == after.value,
                "fifty_repair_statement_changed"
            );
            let mut permitted = before.clone();
            permitted.job = after.job.clone();
            permitted.stake.utxo.block_daa_score = after.stake.utxo.block_daa_score;
            permitted.token.utxo.block_daa_score = after.token.utxo.block_daa_score;
            permitted.funding.utxo.block_daa_score = after.funding.utxo.block_daa_score;
            ensure!(
                serde_json::to_value(permitted)? == serde_json::to_value(&after)?,
                "fifty_repair_request_identity_changed"
            );
            ensure!(
                after.stake.utxo.block_daa_score > 0
                    && after.stake.utxo.block_daa_score == after.token.utxo.block_daa_score
                    && after.stake.utxo.block_daa_score
                        != crate::config::uint(&old["fifty_origin"]["origin_daa"])?,
                "fifty_repair_birth_unchanged"
            );
            crate::fifty::adapter_for_cell(&after.job)?
                .validate_job_origin(&after.job, &after.job_origin)?;
        }
        ensure!(
            old["inputs"] == replacement["inputs"]
                && old["transaction"]["payload"] == replacement["transaction"]["payload"]
                && old["fee_sompi"] == replacement["fee_sompi"],
            "fifty_repair_financial_inputs_changed"
        );
        crate::wallet::operator::validate_prepared(replacement)?;
        let old_raw = canonical(old)?;
        let new_raw = canonical(replacement)?;
        ensure!(
            new_raw.len() as i64 <= self.limits["max_report_bytes"],
            "fifty_repair_payload_limit"
        );
        self.write(||{
            let current = self.current_fifty_attempt(expected)?;
            let old_id=field(old,"txid")?;let new_id=field(replacement,"txid")?;
            ensure!(old_id!=new_id,"fifty_repair_requires_new_signed_variant");
            let family:Option<String>=self.db.query_row("SELECT family_id FROM fifty_variants WHERE txid=?",[old_id],|r|r.get(0)).optional()?;
            let family=family.unwrap_or_else(||old_id.to_owned());
            let accepted:bool=self.db.query_row("SELECT EXISTS(SELECT 1 FROM wallet_transactions w JOIN fifty_variants v USING(txid) WHERE v.family_id=? AND w.status='confirmed')",[&family],|r|r.get(0))?;
            ensure!(!accepted,"fifty_repair_family_already_confirmed");
            let count:i64=self.db.query_row("SELECT count(*) FROM fifty_variants WHERE family_id=?",[&family],|r|r.get(0))?;
            let known:bool=self.db.query_row("SELECT EXISTS(SELECT 1 FROM fifty_variants WHERE txid=?)",[new_id],|r|r.get(0))?;
            ensure!(known || count<50,"fifty_repair_variant_limit");
            let usage:i64=self.db.query_row(concat!(
"SELECT (SELECT coalesce(sum(length(CAST(payload AS BLOB))),0) FROM fifty_variants)+(SELECT ",
"coalesce(sum(length(CAST(payload AS BLOB))),0) FROM wallet_transactions)+(SELECT ",
"coalesce(sum(length(CAST(payload AS BLOB))),0) FROM reports)"
),[],|r|r.get(0))?;
            ensure!(usage+old_raw.len() as i64+new_raw.len() as i64<=self.limits["max_outbox_bytes"],"fifty_repair_archive_limit");
            let existing:bool=self.db.query_row("SELECT EXISTS(SELECT 1 FROM wallet_transactions WHERE txid=?)",[new_id],|r|r.get(0))?;
            if !existing {self.capacity("wallet_transactions","max_reports",Some(&new_raw),"max_outbox_bytes")?;}
            self.db.execute("INSERT OR IGNORE INTO fifty_variants VALUES(?,?,?)",params![old_id,family,old_raw])?;
            if let Some(row)=self.rows("SELECT family_id,payload FROM fifty_variants WHERE txid=?",[new_id])?.first(){
                let frozen:Value=serde_json::from_str(field(row,"payload")?)?;
                ensure!(row["family_id"]==family && frozen["transaction"]==replacement["transaction"] && frozen["inputs"]==replacement["inputs"],"fifty_repair_archive_identity_changed");
            }
            self.db.execute("INSERT OR IGNORE INTO fifty_variants VALUES(?,?,?)",params![new_id,family,new_raw])?;
            let receipt=self.rows("SELECT job_id,node_key FROM fifty_receipts WHERE txid=?",[old_id])?.pop().context("fifty_repair_receipt_owner_missing")?;
            self.db.execute("INSERT OR IGNORE INTO fifty_receipts VALUES(?,?,?)",params![field(&receipt,"job_id")?,field(&receipt,"node_key")?,new_id])?;
            let submitted:bool=self.db.query_row("SELECT EXISTS(SELECT 1 FROM wallet_transactions w JOIN fifty_variants v USING(txid) WHERE v.family_id=? AND w.status='submitted')",[&family],|r|r.get(0))?;
            let next_status=if current["status"]=="submitted" || submitted {"submitted"} else {"prepared"};
            self.db.execute("UPDATE wallet_transactions SET status='expired' WHERE txid IN(SELECT txid FROM fifty_variants WHERE family_id=?)",[&family])?;
            self.db.execute("INSERT INTO wallet_transactions VALUES(?,?,?) ON CONFLICT(txid) DO UPDATE SET payload=excluded.payload,status=excluded.status",params![new_id,new_raw,next_status])?;
            Ok(())
        })
    }
    pub(super) fn adopt_accepted_fifty_variants(&self, accepted: &BTreeSet<String>) -> Result<()> {
        if accepted.is_empty() {
            return Ok(());
        }
        let variants = self.rows("SELECT * FROM fifty_variants ORDER BY family_id,txid", [])?;
        let mut winners: BTreeMap<String, &Value> = BTreeMap::new();
        for variant in &variants {
            if accepted.contains(field(variant, "txid")?) {
                ensure!(
                    winners
                        .insert(field(variant, "family_id")?.to_owned(), variant)
                        .is_none(),
                    "fifty_repair_conflicting_accepted_variants"
                );
            }
        }
        for (family, winner) in winners {
            let id = field(winner, "txid")?;
            let confirmed=self.rows("SELECT w.txid FROM wallet_transactions w JOIN fifty_variants v USING(txid) WHERE v.family_id=? AND w.status='confirmed'",[&family])?;
            ensure!(
                confirmed.iter().all(|r| r["txid"] == id),
                "fifty_repair_conflicting_confirmed_variants"
            );
            self.db.execute("UPDATE wallet_transactions SET status='expired' WHERE txid IN(SELECT txid FROM fifty_variants WHERE family_id=?) AND txid<>?",params![family,id])?;
            self.db.execute("INSERT INTO wallet_transactions VALUES(?,?,'submitted') ON CONFLICT(txid) DO NOTHING",params![id,field(winner,"payload")?])?;
        }
        Ok(())
    }
}
