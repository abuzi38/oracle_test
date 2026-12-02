//! Durable outbox checks and fair, bounded reconciliation off the discovery thread.
use super::*;
pub(super) struct Publication<'a> {
    pub store: &'a Store,
    pub chain: &'a Chain,
    pub broadcast_allowed: bool,
    pub fee_ceiling: u64,
    pub cancellation: &'a Cancellation,
    pub repair_wallet: Option<&'a crate::wallet::Wallet>,
}
impl Publication<'_> {
    pub fn reconcile(&self, time: u64) -> Result<()> {
        for row in self.store.submitted_reports()? {
            if self.cancellation.is_cancelled() {
                break;
            }
            if let Err(error) = self.reconcile_report(&row, time) {
                let code = error
                    .chain()
                    .map(ToString::to_string)
                    .find(|message| message.starts_with("stake_repair_"));
                crate::logging::event(code.as_deref().unwrap_or("report_submission_unresolved"));
            }
        }
        for row in self.store.recoverable_wallet_transactions()? {
            if self.cancellation.is_cancelled() {
                break;
            }
            if let Err(error) = self.reconcile_wallet(&row) {
                let code = error
                    .chain()
                    .map(ToString::to_string)
                    .find(|message| message.starts_with("stake_repair_"));
                crate::logging::event(code.as_deref().unwrap_or("operator_submission_unresolved"));
            }
        }
        Ok(())
    }
    /// One RPC-bearing item per pulse, rotating across reports and operator intents.
    pub fn reconcile_next(&self, time: u64, after: &mut Option<String>) -> Result<()> {
        let mut items = vec![];
        for row in self.store.submitted_reports()? {
            items.push((report_key(&row)?, 0, row));
        }
        for row in self.store.pending_reports()? {
            items.push((report_key(&row)?, 1, row));
        }
        for row in self.store.recoverable_wallet_transactions()? {
            items.push((format!("wallet:{}", text(&row["txid"])?), 2, row));
        }
        items.sort_by(|a, b| a.0.cmp(&b.0));
        let index = after
            .as_ref()
            .and_then(|last| items.iter().position(|(key, _, _)| key > last))
            .unwrap_or(0);
        let Some((key, kind, row)) = items.get(index) else {
            return Ok(());
        };
        *after = Some(key.clone());
        if self.cancellation.is_cancelled() {
            return Ok(());
        }
        let outcome = match kind {
            0 => self.reconcile_report(row, time),
            1 => self.publish_report(row, time),
            _ => self.reconcile_wallet(row),
        };
        if let Err(error) = outcome {
            let code = error
                .chain()
                .map(ToString::to_string)
                .find(|message| message.starts_with("stake_repair_"));
            crate::logging::event(code.as_deref().unwrap_or("outbox_item_unresolved"));
        }
        Ok(())
    }
    fn reconcile_report(&self, row: &Value, time: u64) -> Result<()> {
        let id = text(&row["job_id"])?;
        let index = uint(&row["round_index"])?;
        let Some(row) = self.prepare_report_retry(row, time)? else {
            return Ok(());
        };
        self.verify_paid_report(&row, time, false)?;
        if self.broadcast_allowed && !self.cancellation.is_cancelled() {
            self.store
                .mark_submitted(id, index as i64, text(&row["payload"]["txid"])?)?;
            self.chain.submit(&row["payload"])?;
        }
        Ok(())
    }
    fn reconcile_wallet(&self, row: &Value) -> Result<()> {
        let p = &row["payload"];
        let txid = text(&row["txid"])?;
        if row["status"] == "prepared" {
            // Selection admits only frozen automatic governance claims here.
            // Persist before any RPC send, including recovery after a restart.
            if !self.broadcast_allowed || self.cancellation.is_cancelled() {
                return Ok(());
            }
            self.store
                .mark_wallet_transaction(text(&row["txid"])?, "submitted")?;
        }
        if self.chain.is_confirmed(p)? {
            self.store
                .mark_wallet_transaction(text(&row["txid"])?, "confirmed")?;
            if self
                .store
                .wallet_delivery(txid)?
                .is_some_and(|delivery| delivery["status"] != "replaced")
            {
                self.store.record_wallet_delivery(txid, "confirmed", None)?;
            }
        } else if self.chain.is_in_mempool(p).unwrap_or(false) {
            // Keep submitted and reserved until accepted-chain reconciliation.
            if self
                .store
                .wallet_delivery(txid)?
                .is_some_and(|delivery| delivery["status"] != "replaced")
            {
                self.store.record_wallet_delivery(txid, "accepted", None)?;
            }
            return Ok(());
        } else if self.store.wallet_delivery(text(&row["txid"])?)?.is_some() {
            // Explicit operator commands are one-shot, including unknown outcomes
            // and older versions in a manually requested fee replacement chain.
            return Ok(());
        } else if self.broadcast_allowed && !self.cancellation.is_cancelled() {
            let refreshed = refresh_report_inputs(self.chain, p)?;
            self.verify_fee(&refreshed)?;
            // A carried claim must remain valid with the live native DAA values.
            // No claim signature or financial input is ever replaced here.
            crate::wallet::operator::validate_prepared(&refreshed)?;
            if refreshed["input_utxos"] != p["input_utxos"] {
                let mut expected = row.clone();
                // The initial prepared -> submitted transition is persisted above.
                expected["status"] = json!("submitted");
                self.store
                    .refresh_automatic_claim_observation(&expected, &refreshed)?;
            }
            if !self.cancellation.is_cancelled() {
                self.chain.submit(&refreshed)?;
            }
        }
        Ok(())
    }
    pub fn publish_pending(&self, time: u64) -> Result<()> {
        for row in self.store.pending_reports()? {
            if self.cancellation.is_cancelled() {
                break;
            }
            self.publish_report(&row, time)?;
        }
        Ok(())
    }
    /// Newly frozen results get their own immediate attempt, never an entire backlog.
    pub fn publish_round(&self, key: &RoundKey, time: u64) -> Result<()> {
        if let Some(row) = self.store.get_report(&key.0, key.1 as i64)?
            && row["status"] == "prepared"
        {
            self.publish_report(&row, time)?;
        }
        Ok(())
    }
    fn publish_report(&self, row: &Value, time: u64) -> Result<()> {
        let Some(refreshed) = self.prepare_report_retry(row, time)? else {
            return Ok(());
        };
        let row = &refreshed;
        let id = text(&row["job_id"])?;
        let index = uint(&row["round_index"])?;
        if !in_deadline(&self.job(id)?, index, time)? {
            self.store.mark_expired(id, index as i64)?;
            return Ok(());
        }
        self.verify_paid_report(row, time, true)?;
        if self.broadcast_allowed && !self.cancellation.is_cancelled() {
            self.store
                .mark_submitted(id, index as i64, text(&row["payload"]["txid"])?)?;
            self.chain.submit(&row["payload"])?;
        }
        Ok(())
    }
    /// Authenticate changed acceptance metadata without freeing a single input.
    fn prepare_report_retry(&self, row: &Value, time: u64) -> Result<Option<Value>> {
        let id = text(&row["job_id"])?;
        let round = uint(&row["round_index"])? as i64;
        let frozen = &row["payload"];
        let mut variants = vec![frozen.clone()];
        variants.extend(
            frozen["daa_repair_history"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
        );
        let mut accepted = std::collections::BTreeSet::new();
        let mut in_mempool = false;
        for variant in &variants {
            if self.chain.is_confirmed(variant)? {
                accepted.insert(text(&variant["txid"])?.to_owned());
            } else {
                in_mempool |= self.chain.is_in_mempool(variant).unwrap_or(false);
            }
        }
        ensure!(
            accepted.len() <= 1,
            "stake_repair_conflicting_accepted_view"
        );
        if !accepted.is_empty() {
            self.store.adopt_accepted_report_variants(&accepted)?;
            let current = self
                .store
                .get_report(id, round)?
                .context("stake_repair_report_missing")?;
            self.store
                .mark_submitted(id, round, text(&current["payload"]["txid"])?)?;
            self.store.mark_confirmed(id, round)?;
            return Ok(None);
        }
        if in_mempool {
            return Ok(None);
        }
        let live = refresh_report_inputs(self.chain, frozen)?;
        if live["input_utxos"] == frozen["input_utxos"] {
            return Ok(Some(row.clone()));
        }
        self.store
            .check_paid_report_repair(id, text(&frozen["reward_node_key"])?)?;
        let replacement = if crate::wallet::operator::validate_prepared(&live).is_ok() {
            live
        } else {
            let wallet = self
                .repair_wallet
                .context("stake_repair_deferred_signer_unavailable")?;
            let bytes = hex::decode(text(&frozen["transaction"]["payload"])?)?;
            let envelope = crate::attested::ProofEnvelope::decode(&bytes)?;
            ensure!(
                envelope.stake.gate_birth_daa == 0,
                "stake_repair_deferred_noninitial_vm_failure"
            );
            let record = self.job(id)?;
            ensure!(
                in_deadline(&record, round as u64, time)?,
                "stake_repair_deferred_job_expired"
            );
            self.chain.check_job(&record)?;
            let initial = crate::attested::StakeState {
                network: envelope.answer.network,
                node: envelope.answer.node,
                amount_atoms: envelope.stake.amount_atoms,
                origin_author: envelope.stake.origin_author,
                birth_daa: 0,
            };
            let proofs = live["input_utxos"]
                .as_array()
                .context("stake_repair_missing_inputs")?;
            ensure!(proofs.len() >= 3, "stake_repair_missing_funding");
            let stake = json!({"protocol":4,"network_id":hex::encode(initial.network),"node_key":hex::encode(initial.node),"amount_raw":initial.amount_atoms.to_string(),"birth_daa":"0","genesis_author":{"transactionId":hex::encode(initial.origin_author.txid),"index":initial.origin_author.index},"gate":proofs[0],"token":proofs[1]});
            let answer = json!({"round":envelope.answer.round,"observed_at":envelope.answer.observed_at,"values":envelope.answer.values});
            let request = json!({"operation":"attested-answer","node_key":hex::encode(initial.node),"network_id":hex::encode(initial.network),"job_id":hex::encode(envelope.answer.job),"answer":answer,"stake":stake,"job_record":record,"funding_utxos":&proofs[2..],"fee_rate_milli":frozen["fee_rate_milli"],"max_fee_sompi":self.fee_ceiling.to_string()});
            let mut rebuilt = wallet.call("attested-answer", request.clone())?;
            crate::wallet::operator::attach_input_proofs(&mut rebuilt, &request)?;
            crate::wallet::operator::validate_prepared(&rebuilt)?;
            crate::wallet::operator::validate_inputs(self.chain, &rebuilt)?;
            for field in [
                "reward_answer",
                "reward_payment_id",
                "reward_node_key",
                "fee_rate_milli",
            ] {
                rebuilt[field] = frozen[field].clone();
            }
            rebuilt
        };
        self.verify_fee(&replacement)?;
        self.store
            .repair_paid_report(id, round, row, &replacement)?;
        self.store.get_report(id, round)
    }
    fn verify_paid_report(&self, row: &Value, time: u64, _prepared: bool) -> Result<()> {
        let p = &row["payload"];
        let record = self.job(text(&row["job_id"])?)?;
        let index = uint(&row["round_index"])?;
        ensure!(
            record["manifest"]["payment"].is_object() && in_deadline(&record, index, time)?,
            "paid round expired"
        );
        self.verify_fee(p)?;
        crate::wallet::operator::validate_prepared(p)?;
        self.chain.check_job(&record)?;
        let head = self
            .store
            .reward_head(text(&record["job_id"])?)?
            .context("payment genesis missing")?;
        let payment: crate::governance::PaymentState =
            serde_json::from_value(head["state"].clone())?;
        let node: [u8; 32] = hex::decode(text(&p["reward_node_key"])?)?
            .try_into()
            .map_err(|_| anyhow::anyhow!("node key differs"))?;
        let native: kaspa_consensus_core::tx::Transaction =
            crate::chain::rpc::to_native_transaction(&p["transaction"])?.try_into()?;
        let proofs = p["input_utxos"]
            .as_array()
            .context("answer input proofs missing")?;
        let entries = proofs
            .iter()
            .map(|row| {
                let u = &row["utxoEntry"];
                Ok(kaspa_consensus_core::tx::UtxoEntry::new(
                    uint(&u["amount"])?,
                    kaspa_consensus_core::tx::ScriptPublicKey::new(
                        u16::try_from(uint(&u["scriptPublicKey"]["version"])?)?,
                        hex::decode(text(&u["scriptPublicKey"]["scriptPublicKey"])?)?.into(),
                    ),
                    uint(&u["blockDaaScore"])?,
                    u["isCoinbase"].as_bool().context("coinbase flag missing")?,
                    u["covenantId"].as_str().map(str::parse).transpose()?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let job: [u8; 32] = hex::decode(text(&record["job_id"])?)?
            .try_into()
            .map_err(|_| anyhow::anyhow!("invalid job transaction ID"))?;
        let verified = crate::attested_consumer::verify_answer(
            &native,
            &entries,
            &crate::attested_consumer::ExpectedAnswer {
                network: payment.network,
                job,
                round: index,
                publication_daa: uint(&self.chain.state()?["virtualDaaScore"])?,
            },
        )?;
        ensure!(
            verified.envelope().answer.node == node
                && serde_json::to_value(&verified.envelope().answer)?["values"]
                    == p["reward_answer"]["values"]
                && p["reward_payment_id"] == record["job_id"]
                && p["reward_answer"]["round"] == index,
            "paid answer binding differs"
        );
        Ok(())
    }
    fn verify_fee(&self, p: &Value) -> Result<()> {
        ensure!(
            uint(&p["fee_sompi"])? <= self.fee_ceiling,
            "frozen transaction exceeds current fee ceiling"
        );
        Ok(())
    }
    fn job(&self, id: &str) -> Result<Value> {
        self.store
            .jobs()?
            .into_iter()
            .find(|j| j["job_id"] == id)
            .context("outbox job missing")
    }
}
fn report_key(row: &Value) -> Result<String> {
    Ok(format!(
        "report:{}:{:020}",
        text(&row["job_id"])?,
        uint(&row["round_index"])?
    ))
}

/// Only native DAA observation fields may differ. Output identity, assets and
/// exact financial outpoints remain frozen; unavailable inputs fail closed.
pub(super) fn refresh_report_inputs(chain: &Chain, frozen: &Value) -> Result<Value> {
    chain.state()?;
    crate::wallet::operator::validate_prepared(frozen)?;
    let proofs = frozen["input_utxos"]
        .as_array()
        .context("stake_repair_missing_inputs")?;
    let mut addresses = std::collections::BTreeSet::new();
    for proof in proofs {
        addresses.insert(crate::chain::contracts::address(&hex::decode(text(
            &proof["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"],
        )?)?)?);
    }
    let response = chain
        .rpc
        .call("getUtxosByAddresses", &json!({"addresses":addresses}))?;
    let rows = response["entries"]
        .as_array()
        .context("stake_repair_invalid_utxo_response")?;
    ensure!(rows.len() <= 10000, "stake_repair_utxo_response_limit");
    let point = |row: &Value| -> Result<(String, u64)> {
        Ok((
            crate::config::hex32(&row["outpoint"]["transactionId"])?.to_owned(),
            uint(&row["outpoint"]["index"])?,
        ))
    };
    let mut found = std::collections::BTreeMap::new();
    for row in rows {
        ensure!(
            found.insert(point(row)?, row).is_none(),
            "stake_repair_duplicate_live_outpoint"
        );
    }
    let mut refreshed = proofs.clone();
    for (old, new) in proofs.iter().zip(&mut refreshed) {
        let actual = found
            .get(&point(old)?)
            .context("stake_repair_input_not_live")?;
        let before = &old["utxoEntry"];
        let now = &actual["utxoEntry"];
        ensure!(
            uint(&before["amount"])? == uint(&now["amount"])?
                && before["scriptPublicKey"] == now["scriptPublicKey"]
                && before["covenantId"] == now["covenantId"]
                && before["isCoinbase"] == false
                && now["isCoinbase"] == false,
            "stake_repair_input_identity_changed"
        );
        if uint(&before["blockDaaScore"])? != uint(&now["blockDaaScore"])? {
            new["utxoEntry"]["blockDaaScore"] = uint(&now["blockDaaScore"])?.to_string().into();
        }
    }
    let mut updated = frozen.clone();
    updated["input_utxos"] = json!(refreshed);
    Ok(updated)
}

#[cfg(test)]
#[path = "reconcile_tests.rs"]
mod tests;
