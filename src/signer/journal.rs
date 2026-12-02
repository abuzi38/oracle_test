use crate::{
    config::{text, uint},
    protocol,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, path::Path};

pub(super) struct Journal(Connection);
fn hash(value: &Value) -> Result<String> {
    Ok(hex::encode(Sha256::digest(protocol::canonical(value)?)))
}
fn intent(request: &Value) -> Result<String> {
    let mut value = request.clone();
    let map = value
        .as_object_mut()
        .context("signer request object required")?;
    for field in [
        "fee_rate_milli",
        "minimum_relay_fee_rate_milli",
        "max_fee_sompi",
    ] {
        map.remove(field);
    }
    hash(&value)
}
fn inputs(prepared: &Value) -> Result<BTreeSet<String>> {
    let mut result = BTreeSet::new();
    for item in prepared["inputs"]
        .as_array()
        .context("signed input identities missing")?
    {
        ensure!(
            result.insert(format!(
                "{}:{}",
                text(&item["txid"])?,
                uint(&item["index"])?
            )),
            "duplicate signer input"
        );
    }
    ensure!(!result.is_empty(), "empty signer input set");
    Ok(result)
}
fn extra_funding(request: &Value) -> Result<Vec<crate::fifty::FundingInput>> {
    if request["fifty_extra_funding"].is_null() {
        return Ok(Vec::new());
    }
    Ok(serde_json::from_value(
        request["fifty_extra_funding"].clone(),
    )?)
}
fn semantic(request: &Value) -> Result<Option<(String, String)>> {
    let operation = text(&request["operation"])?;
    if operation == "stake-v5-reclaim" {
        crate::wallet::receipts::validate_v5_reclaim(request, text(&request["node_key"])?)?;
        let point = &request["receipt"]["utxo"]["outpoint"];
        return Ok(Some((
            format!(
                "stake-v5-reclaim:{}:{}:{}",
                text(&point["transactionId"])?,
                uint(&point["index"])?,
                text(&request["node_key"])?
            ),
            hash(
                &serde_json::json!({"stake":request["stake"],"state":request["receipt"]["state"]}),
            )?,
        )));
    }
    if operation == "attested-reclaim" {
        let node: [u8; 32] = hex::decode(text(&request["node_key"])?)?
            .try_into()
            .map_err(|_| anyhow::anyhow!("invalid reclaim node"))?;
        crate::attested::builder::validate_reclaim(request, node)?;
        let (stake, state) = crate::attested::builder::reclaim_state(request, node)?;
        let point = &request["receipt"]["utxo"]["outpoint"];
        return Ok(Some((
            format!(
                "attested-reclaim:{}:{}:{}",
                text(&point["transactionId"])?,
                uint(&point["index"])?,
                text(&request["node_key"])?
            ),
            hash(&serde_json::json!({"stake":stake,"state":state}))?,
        )));
    }
    if operation == "fifty-activate" {
        let mut r: crate::fifty::ActivationRequest =
            serde_json::from_value(request["activation"].clone())?;
        if r.consumer.is_some() {
            return Ok(None);
        }
        let key = format!(
            "fifty-activate:{}:{}",
            r.job.id()?,
            text(&request["node_key"])?
        );
        for cell in [&mut r.job, &mut r.pledge, &mut r.token] {
            cell.utxo.block_daa_score = 0;
        }
        r.funding.utxo.block_daa_score = 0;
        r.funding.fee = 0;
        let mut extras = extra_funding(request)?;
        for extra in &mut extras {
            extra.utxo.block_daa_score = 0;
            extra.fee = 0;
        }
        // Existing no-extra activation commitments must survive an update.
        if extras.is_empty() {
            return Ok(Some((key, hash(&serde_json::to_value(r)?)?)));
        }
        return Ok(Some((
            key,
            hash(&serde_json::json!({"activation":r,"extra_funding":extras}))?,
        )));
    }
    if matches!(operation, "fifty-receipt" | "fifty-admit") {
        let (job, origin, value) = if operation == "fifty-admit" {
            let r: crate::fifty::AdmissionRequest =
                serde_json::from_value(request["admission"].clone())?;
            (r.job, r.stake_origin, r.value)
        } else {
            let r: crate::fifty::ReceiptRequest =
                serde_json::from_value(request["receipt"].clone())?;
            (r.job, r.stake_origin, r.value)
        };
        let key = format!("{operation}:{}:{}", job.id()?, text(&request["node_key"])?);
        let statement = serde_json::json!({"value":hex::encode(value),"stake_origin":origin,"node":request["node_key"]});
        return Ok(Some((key, hash(&statement)?)));
    }
    if operation != "attested-answer" {
        return Ok(None);
    }
    let answer = &request["answer"];
    let stake = &request["stake"];
    let key = format!(
        "attested-answer:{}:{}:{}:{}",
        text(&request["network_id"])?,
        text(&request["job_id"])?,
        uint(&answer["round"])?,
        text(&request["node_key"])?
    );
    // The canonical origin identifies the immutable stake. Current Gate/Token
    // outpoints and the first-transition birth field may change after delivery;
    // they must never permit a second independent statement for this job.
    let value = serde_json::json!({"answer":answer,"network":request["network_id"],"node":request["node_key"],"stake_protocol":stake["protocol"],"stake_node":stake["node_key"],"stake_network":stake["network_id"],"stake_amount":stake["amount_raw"],"stake_author":stake["genesis_author"],"stake_id":stake["gate"]["utxoEntry"]["covenantId"]});
    Ok(Some((key, hash(&value)?)))
}
/// Reorg repair is confined to the first, uninitialized Gate. Both transactions
/// consume the identical ordered inputs, so they cannot both become accepted.
/// The signer still checks these new UTXO entries against RPC before releasing
/// or committing the newly constructed signature.
fn first_birth_repair(request: &Value, prepared: &Value) -> Result<bool> {
    if request["operation"] == "fifty-activate" {
        let r: crate::fifty::ActivationRequest =
            serde_json::from_value(request["activation"].clone())?;
        if r.consumer.is_some()
            || r.job.utxo.block_daa_score == 0
            || r.pledge.utxo.block_daa_score != r.job.utxo.block_daa_score
            || r.token.utxo.block_daa_score != r.job.utxo.block_daa_score
        {
            return Ok(false);
        }
        let old = prepared["input_utxos"]
            .as_array()
            .context("fifty activation repair input proofs required")?;
        let identities = prepared["inputs"]
            .as_array()
            .context("fifty activation repair identities required")?;
        let extras = extra_funding(request)?;
        if old.len() != 4 + extras.len()
            || identities.len() != 4 + extras.len()
            || uint(&old[0]["utxoEntry"]["blockDaaScore"])? == r.job.utxo.block_daa_score
        {
            return Ok(false);
        }
        let mut candidates = vec![
            (&r.job.outpoint, &r.job.utxo),
            (&r.pledge.outpoint, &r.pledge.utxo),
            (&r.token.outpoint, &r.token.utxo),
            (&r.funding.outpoint, &r.funding.utxo),
        ];
        candidates.extend(extras.iter().map(|extra| (&extra.outpoint, &extra.utxo)));
        for ((point, entry), (previous, identity)) in
            candidates.into_iter().zip(old.iter().zip(identities))
        {
            if identity["txid"] != point.transaction_id.to_string()
                || identity["index"] != point.index
            {
                return Ok(false);
            }
            let mut proof = crate::wallet::native::fifty::proof(point, entry);
            proof["utxoEntry"]["blockDaaScore"] = previous["utxoEntry"]["blockDaaScore"].clone();
            if proof != *previous {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if request["operation"] == "fifty-receipt" {
        let r: crate::fifty::ReceiptRequest = serde_json::from_value(request["receipt"].clone())?;
        let uninitialized = r.stake.state.get("birthDaa")
            == Some(&argent_runtime::ArtifactValue::Bytes(vec![0; 8]))
            && r.stake.state.get("receipt") == Some(&argent_runtime::ArtifactValue::Bool(false));
        let daa = r.stake.utxo.block_daa_score;
        if !uninitialized
            || prepared["fifty_origin"]["gate_birth_daa"] != 0
            || daa == 0
            || r.token.utxo.block_daa_score != daa
            || prepared["fifty_origin"]["origin_daa"] == daa
        {
            return Ok(false);
        }
        ensure!(
            prepared["fifty_origin"]["job_origin"] == serde_json::to_value(r.job_origin)?
                && prepared["fifty_origin"]["stake_origin"]
                    == serde_json::to_value(r.stake_origin)?
                && prepared["fifty_origin"]["stake_id"] == r.stake.id()?.to_string(),
            "fifty repair origin changed"
        );
        let extras = extra_funding(request)?;
        let mut candidates = vec![
            (&r.stake.outpoint, &r.stake.utxo),
            (&r.token.outpoint, &r.token.utxo),
            (&r.funding.outpoint, &r.funding.utxo),
        ];
        candidates.extend(extras.iter().map(|extra| (&extra.outpoint, &extra.utxo)));
        let old = prepared["input_utxos"]
            .as_array()
            .context("fifty repair input proofs required")?;
        let identities = prepared["inputs"]
            .as_array()
            .context("fifty repair input identities required")?;
        if old.len() != 3 + extras.len() || identities.len() != 3 + extras.len() {
            return Ok(false);
        }
        for ((point, entry), (previous, identity)) in
            candidates.into_iter().zip(old.iter().zip(identities))
        {
            if identity["txid"] != point.transaction_id.to_string()
                || identity["index"] != point.index
            {
                return Ok(false);
            }
            let mut proof = crate::wallet::native::fifty::proof(point, entry);
            // Birth coordinates may move after reacceptance; amount, scripts,
            // asset identity and exact ordered financial inputs may not change.
            proof["utxoEntry"]["blockDaaScore"] = previous["utxoEntry"]["blockDaaScore"].clone();
            if proof != *previous {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    if request["stake"]["birth_daa"] != "0" || prepared["envelope"]["stake"]["gate_birth_daa"] != 0
    {
        return Ok(false);
    }
    let gate = &request["stake"]["gate"];
    let token = &request["stake"]["token"];
    let gate_daa = uint(&gate["utxoEntry"]["blockDaaScore"])?;
    if gate_daa == 0
        || uint(&token["utxoEntry"]["blockDaaScore"])? != gate_daa
        || uint(&prepared["input_utxos"][0]["utxoEntry"]["blockDaaScore"])? == gate_daa
    {
        return Ok(false);
    }
    let mut points = vec![&gate["outpoint"], &token["outpoint"]];
    let funding = request["funding_utxos"]
        .as_array()
        .context("answer funding required")?;
    points.extend(funding.iter().map(|u| &u["outpoint"]));
    let old = prepared["inputs"]
        .as_array()
        .context("frozen input identities required")?;
    if points.len() != old.len() {
        return Ok(false);
    }
    Ok(points.iter().zip(old).all(|(point, old)| {
        point["transactionId"] == old["txid"] && point["index"] == old["index"]
    }))
}
impl Journal {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        let application: i64 = db.query_row("PRAGMA application_id", [], |row| row.get(0))?;
        let populated:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%')",[],|row|row.get(0))?;
        ensure!(
            application == 0x4f535134 || (application == 0 && !populated),
            "signer_attested_v4_database_required_keep_previous_journal"
        );
        db.execute_batch("PRAGMA application_id=1330860340;")?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; CREATE TABLE IF NOT EXISTS signer_responses(request_hash TEXT PRIMARY KEY, intent_hash TEXT NOT NULL, response TEXT NOT NULL); CREATE TABLE IF NOT EXISTS signer_inputs(outpoint TEXT NOT NULL, intent_hash TEXT NOT NULL, PRIMARY KEY(outpoint,intent_hash)); CREATE TABLE IF NOT EXISTS signer_semantics(action_key TEXT PRIMARY KEY, semantic_hash TEXT NOT NULL, intent_hash TEXT NOT NULL, response TEXT NOT NULL);")?;
        Ok(Self(db))
    }
    pub fn existing(&self, request: &Value) -> Result<Option<Value>> {
        let exact = self
            .0
            .query_row(
                "SELECT response FROM signer_responses WHERE request_hash=?1",
                [hash(request)?],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        if let Some(value) = exact {
            return Ok(Some(serde_json::from_str(&value)?));
        }
        if let Some((key, digest)) = semantic(request)?
            && let Some((old,old_intent,response))=self.0.query_row("SELECT semantic_hash,intent_hash,response FROM signer_semantics WHERE action_key=?1",[key],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?))).optional()? {
                ensure!(old==digest,"conflicting statement for the same job round");
                let frozen:Value=serde_json::from_str(&response)?;
                // Explicit owner reclaim may reprice the same financial
                // inputs. The intent hash excludes only fee policy fields;
                // receipt identity/state and every funding proof remain bound.
                if matches!(text(&request["operation"])?,"attested-reclaim"|"stake-v5-reclaim") && old_intent==intent(request)? { return Ok(None); }
                // A competitor may consume the previous job head while leaving
                // this node's stake, receipt and funding live. The request policy
                // already proves the replacement canonical head through RPC.
                // Both statements retain the same value and immutable stake;
                // each admission still consumes exactly one exclusive job head.
                if request["operation"]=="fifty-admit" && old_intent!=intent(request)? {
                    let r:crate::fifty::AdmissionRequest=serde_json::from_value(request["admission"].clone())?;
                    let old_job=&frozen["inputs"][2];
                    ensure!(old_job["txid"].is_string() && old_job["index"].is_u64(),"frozen fifty job input missing");
                    if old_job["txid"]!=r.job.outpoint.transaction_id.to_string() || old_job["index"]!=r.job.outpoint.index {
                        return Ok(None);
                    }
                }
                if old_intent!=intent(request)? && first_birth_repair(request,&frozen)? {return Ok(None);}
                return Ok(Some(frozen));
        }
        Ok(None)
    }
    pub fn record(&mut self, request: &Value, prepared: &Value) -> Result<()> {
        let request_hash = hash(request)?;
        let intent_hash = intent(request)?;
        let transaction = self.0.transaction()?;
        for outpoint in inputs(prepared)? {
            // Audit, not a second reservation system: the worker outbox owns
            // delivery/reconciliation and consensus rejects double spends.
            transaction.execute(
                "INSERT OR IGNORE INTO signer_inputs(outpoint,intent_hash) VALUES(?1,?2)",
                params![outpoint, intent_hash],
            )?;
        }
        transaction.execute(
            "INSERT INTO signer_responses(request_hash,intent_hash,response) VALUES(?1,?2,?3)",
            params![request_hash, intent_hash, serde_json::to_string(prepared)?],
        )?;
        if let Some((key, digest)) = semantic(request)? {
            let previous = transaction
                .query_row(
                    "SELECT semantic_hash FROM signer_semantics WHERE action_key=?1",
                    [&key],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            ensure!(
                previous.is_none_or(|value| value == digest),
                "conflicting statement for the same job round"
            );
            transaction.execute("INSERT INTO signer_semantics(action_key,semantic_hash,intent_hash,response) VALUES(?1,?2,?3,?4) ON CONFLICT(action_key) DO UPDATE SET intent_hash=excluded.intent_hash,response=excluded.response",params![key,digest,intent_hash,serde_json::to_string(prepared)?])?;
        }
        transaction.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn public_activation_repair_only_changes_acceptance_daa_and_recovers_old_variant() -> Result<()>
    {
        use crate::fifty::{ActivationRequest, ChainCell, FundingInput};
        use kaspa_consensus_core::tx::{TransactionOutpoint, UtxoEntry};
        let point = TransactionOutpoint::new(kaspa_consensus_core::Hash::from_bytes([7; 32]), 0);
        let script = crate::wallet::native::p2pk(&[2; 32]);
        let job = ChainCell {
            actor: crate::fifty::JOB.into(),
            state: argent_runtime::state! {authorityKind:0i64},
            outpoint: point,
            utxo: UtxoEntry::new(
                101 * crate::fifty::KAS,
                script.clone(),
                100,
                false,
                Some(kaspa_consensus_core::Hash::from_bytes([8; 32])),
            ),
        };
        let mut pledge = job.clone();
        pledge.outpoint.index = 1;
        let mut token = job.clone();
        token.outpoint.index = 2;
        let activation = ActivationRequest {
            job,
            pledge,
            token,
            job_origin: point,
            consumer: None,
            manifest: b"fixed-manifest".to_vec(),
            funding: FundingInput {
                outpoint: TransactionOutpoint::new(
                    kaspa_consensus_core::Hash::from_bytes([9; 32]),
                    0,
                ),
                utxo: UtxoEntry::new(100_000_000, script.clone(), 50, false, None),
                change_script: script,
                fee: 10_000,
            },
        };
        let request = |r: &ActivationRequest| json!({"operation":"fifty-activate","node_key":"02".repeat(32),"activation":r});
        let prepared = |r: &ActivationRequest, label: &str| json!({"inputs":[{"txid":r.job.outpoint.transaction_id.to_string(),"index":0},{"txid":r.pledge.outpoint.transaction_id.to_string(),"index":1},{"txid":r.token.outpoint.transaction_id.to_string(),"index":2},{"txid":r.funding.outpoint.transaction_id.to_string(),"index":0}],"input_utxos":[crate::wallet::native::fifty::proof(&r.job.outpoint,&r.job.utxo),crate::wallet::native::fifty::proof(&r.pledge.outpoint,&r.pledge.utxo),crate::wallet::native::fifty::proof(&r.token.outpoint,&r.token.utxo),crate::wallet::native::fifty::proof(&r.funding.outpoint,&r.funding.utxo)],"transaction":label});
        let directory = tempfile::tempdir()?;
        let mut journal = Journal::open(&directory.path().join("signer.sqlite3"))?;
        let original = request(&activation);
        let old = prepared(&activation, "origin100");
        journal.record(&original, &old)?;
        let mut changed = activation.clone();
        changed.job.utxo.block_daa_score = 101;
        changed.pledge.utxo.block_daa_score = 101;
        changed.token.utxo.block_daa_score = 101;
        assert!(journal.existing(&request(&changed))?.is_none());
        let new = prepared(&changed, "origin101");
        journal.record(&request(&changed), &new)?;
        assert_eq!(journal.existing(&original)?, Some(old));
        assert_eq!(journal.existing(&request(&changed))?, Some(new.clone()));
        // Extra ordinary funding keeps exact ordered financial identities while
        // allowing only live acceptance-DAA metadata to move after a reorg.
        let mut extra = activation.funding.clone();
        extra.outpoint.index = 10;
        extra.fee = 0;
        let mut old_extra = prepared(&activation, "extra100");
        old_extra["inputs"]
            .as_array_mut()
            .unwrap()
            .push(json!({"txid":extra.outpoint.transaction_id.to_string(),"index":10}));
        old_extra["input_utxos"]
            .as_array_mut()
            .unwrap()
            .push(crate::wallet::native::fifty::proof(
                &extra.outpoint,
                &extra.utxo,
            ));
        let mut extra_request = request(&changed);
        extra.utxo.block_daa_score += 1;
        extra_request["fifty_extra_funding"] = json!([extra]);
        assert!(first_birth_repair(&extra_request, &old_extra)?);
        let commitment = semantic(&extra_request)?;
        extra_request["fifty_extra_funding"][0]["utxo"]["blockDaaScore"] = json!(52);
        assert_eq!(
            semantic(&extra_request)?,
            commitment,
            "DAA metadata cannot alter financial commitment"
        );
        extra_request["fifty_extra_funding"][0]["outpoint"]["index"] = json!(11);
        assert!(!first_birth_repair(&extra_request, &old_extra)?);
        assert_ne!(semantic(&extra_request)?, commitment);
        let mut substituted = changed.clone();
        substituted.funding.outpoint.index += 1;
        assert!(journal.existing(&request(&substituted)).is_err());
        substituted = changed.clone();
        substituted.manifest.push(0);
        assert!(journal.existing(&request(&substituted)).is_err());
        substituted = changed.clone();
        substituted.job.state.insert(
            "authorityKind".into(),
            argent_runtime::ArtifactValue::Int(1),
        );
        assert!(journal.existing(&request(&substituted)).is_err());
        substituted = changed;
        substituted.job.utxo.block_daa_score = 102;
        assert_eq!(
            journal.existing(&request(&substituted))?,
            Some(new),
            "mixed sibling DAA cannot release another signature"
        );
        Ok(())
    }
    #[test]
    fn fifty_first_birth_repair_keeps_exact_inputs_and_archives_both_daa_variants() -> Result<()> {
        use crate::fifty::{ChainCell, FundingInput, ReceiptRequest};
        use kaspa_consensus_core::tx::{TransactionOutpoint, UtxoEntry};
        let point = TransactionOutpoint::new(kaspa_consensus_core::Hash::from_bytes([7; 32]), 0);
        let script = crate::wallet::native::p2pk(&[2; 32]);
        let stake = ChainCell {
            actor: crate::fifty::STAKE.into(),
            state: argent_runtime::state! {receipt:false,birthDaa:vec![0;8]},
            outpoint: point,
            utxo: UtxoEntry::new(
                100_000_000,
                script.clone(),
                100,
                false,
                Some(kaspa_consensus_core::Hash::from_bytes([8; 32])),
            ),
        };
        let mut token = stake.clone();
        token.outpoint.index = 1;
        let receipt = ReceiptRequest {
            job: stake.clone(),
            stake: stake.clone(),
            token,
            job_origin: point,
            stake_origin: point,
            value: [0; 41],
            funding: FundingInput {
                outpoint: TransactionOutpoint::new(
                    kaspa_consensus_core::Hash::from_bytes([9; 32]),
                    0,
                ),
                utxo: UtxoEntry::new(100_000_000, script.clone(), 50, false, None),
                change_script: script,
                fee: 10_000,
            },
        };
        let request = |r: &ReceiptRequest| json!({"operation":"fifty-receipt","node_key":"02".repeat(32),"receipt":r,"max_fee_sompi":"25000000"});
        let prepared = |r: &ReceiptRequest, label: &str| json!({"inputs":[{"txid":r.stake.outpoint.transaction_id.to_string(),"index":0},{"txid":r.token.outpoint.transaction_id.to_string(),"index":1},{"txid":r.funding.outpoint.transaction_id.to_string(),"index":0}],"input_utxos":[crate::wallet::native::fifty::proof(&r.stake.outpoint,&r.stake.utxo),crate::wallet::native::fifty::proof(&r.token.outpoint,&r.token.utxo),crate::wallet::native::fifty::proof(&r.funding.outpoint,&r.funding.utxo)],"fifty_origin":{"gate_birth_daa":0,"origin_daa":r.stake.utxo.block_daa_score,"job_origin":r.job_origin,"stake_origin":r.stake_origin,"stake_id":r.stake.id().unwrap().to_string()},"transaction":label});
        let directory = tempfile::tempdir()?;
        let mut journal = Journal::open(&directory.path().join("signer.sqlite3"))?;
        let original = request(&receipt);
        let old = prepared(&receipt, "origin100");
        journal.record(&original, &old)?;
        let mut reaccepted = receipt.clone();
        reaccepted.stake.utxo.block_daa_score = 101;
        reaccepted.token.utxo.block_daa_score = 101;
        assert!(journal.existing(&request(&reaccepted))?.is_none());
        let new = prepared(&reaccepted, "origin101");
        journal.record(&request(&reaccepted), &new)?;
        assert_eq!(journal.existing(&request(&reaccepted))?, Some(new.clone()));
        assert_eq!(journal.existing(&original)?, Some(old));
        let mut replacement = reaccepted.clone();
        replacement.funding.outpoint.index = 5;
        replacement.stake.utxo.block_daa_score = 102;
        replacement.token.utxo.block_daa_score = 102;
        assert_eq!(
            journal.existing(&request(&replacement))?,
            Some(new.clone()),
            "no new signature for substituted funding"
        );
        let mut changed = reaccepted.clone();
        changed.stake.utxo.block_daa_score = 102;
        changed.token.utxo.block_daa_score = 102;
        changed.funding.utxo.amount += 1;
        assert_eq!(
            journal.existing(&request(&changed))?,
            Some(new.clone()),
            "no new signature for changed input value"
        );
        changed = reaccepted.clone();
        changed.stake.utxo.block_daa_score = 102;
        assert_eq!(
            journal.existing(&request(&changed))?,
            Some(new),
            "no repair for inconsistent gate/token DAA"
        );
        changed = reaccepted;
        let mut extra = receipt.funding.clone();
        extra.outpoint.index = 10;
        extra.fee = 0;
        let mut old_extra = prepared(&receipt, "extra100");
        old_extra["inputs"]
            .as_array_mut()
            .unwrap()
            .push(json!({"txid":extra.outpoint.transaction_id.to_string(),"index":10}));
        old_extra["input_utxos"]
            .as_array_mut()
            .unwrap()
            .push(crate::wallet::native::fifty::proof(
                &extra.outpoint,
                &extra.utxo,
            ));
        let mut extra_request = request(&changed);
        extra.utxo.block_daa_score += 1;
        extra_request["fifty_extra_funding"] = json!([extra]);
        assert!(first_birth_repair(&extra_request, &old_extra)?);
        extra_request["fifty_extra_funding"][0]["utxo"]["amount"] = json!(100000001);
        assert!(!first_birth_repair(&extra_request, &old_extra)?);
        changed.value[0] = 1;
        assert!(journal.existing(&request(&changed)).is_err());
        Ok(())
    }
    #[test]
    fn fifty_value_commitment_survives_job_head_and_fee_changes() -> Result<()> {
        use crate::fifty::{ChainCell, FundingInput, ReceiptRequest};
        use kaspa_consensus_core::tx::{TransactionOutpoint, UtxoEntry};
        let point = TransactionOutpoint::new(kaspa_consensus_core::Hash::from_bytes([7; 32]), 0);
        let script = crate::wallet::native::p2pk(&[2; 32]);
        let cell = ChainCell {
            actor: crate::fifty::STAKE.into(),
            state: Default::default(),
            outpoint: point,
            utxo: UtxoEntry::new(
                100_000_000,
                script.clone(),
                10,
                false,
                Some(kaspa_consensus_core::Hash::from_bytes([8; 32])),
            ),
        };
        let receipt = ReceiptRequest {
            job: cell.clone(),
            job_origin: point,
            stake: cell.clone(),
            token: cell,
            stake_origin: point,
            value: [0; 41],
            funding: FundingInput {
                outpoint: point,
                utxo: UtxoEntry::new(100_000_000, script.clone(), 10, false, None),
                change_script: script,
                fee: 10_000,
            },
        };
        let request = json!({"operation":"fifty-receipt","node_key":"02".repeat(32),"receipt":receipt,"max_fee_sompi":"25000000"});
        let temporary = tempfile::tempdir()?;
        let mut journal = Journal::open(&temporary.path().join("signer.sqlite3"))?;
        let prepared =
            json!({"inputs":[{"txid":"07".repeat(32),"index":0}],"transaction":"frozen"});
        journal.record(&request, &prepared)?;
        let mut different_head = receipt.clone();
        different_head.job.outpoint.index = 9;
        different_head.funding.fee = 20_000;
        let mut next = request.clone();
        next["receipt"] = serde_json::to_value(&different_head)?;
        assert_eq!(journal.existing(&next)?, Some(prepared));
        different_head.value[0] = 1;
        next["receipt"] = serde_json::to_value(&different_head)?;
        assert!(journal.existing(&next).is_err());
        let admission = crate::fifty::AdmissionRequest {
            job: receipt.job.clone(),
            stake: receipt.stake.clone(),
            token: receipt.token.clone(),
            receipt: receipt.stake.clone(),
            job_origin: point,
            stake_origin: point,
            value: receipt.value,
            funding: receipt.funding.clone(),
            current_daa: 100,
        };
        let admission_request =
            json!({"operation":"fifty-admit","node_key":"02".repeat(32),"admission":admission});
        let frozen = json!({"inputs":[{"txid":"01".repeat(32),"index":0},{"txid":"02".repeat(32),"index":1},{"txid":"07".repeat(32),"index":0}],"transaction":"frozen-admission"});
        journal.record(&admission_request, &frozen)?;
        let mut next_admission = admission.clone();
        next_admission.current_daa += 1;
        let mut next = admission_request.clone();
        next["admission"] = serde_json::to_value(&next_admission)?;
        assert_eq!(journal.existing(&next)?, Some(frozen));
        next_admission.job.outpoint.index = 9;
        next["admission"] = serde_json::to_value(&next_admission)?;
        assert!(
            journal.existing(&next)?.is_none(),
            "accepted competitor permits same-value rebase"
        );
        next_admission.value[0] = 1;
        next["admission"] = serde_json::to_value(&next_admission)?;
        assert!(
            journal.existing(&next).is_err(),
            "rebase never permits a conflicting value"
        );
        Ok(())
    }
    fn request() -> Value {
        json!({"operation":"attested-answer","network_id":"network","job_id":"job","node_key":"node","answer":{"round":0,"observed_at":1,"values":["1.000"]},"stake":{"protocol":4,"node_key":"node","network_id":"network","amount_raw":"700000000000","birth_daa":"0","genesis_author":{"transactionId":"origin","index":0},"gate":{"utxoEntry":{"covenantId":"stake-id"}}},"funding_utxos":["a"],"fee_rate_milli":"1000"})
    }
    #[test]
    fn exact_frozen_reply_and_changed_head_replay_without_equivocation() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("journal");
        let mut journal = Journal::open(&path)?;
        let original = request();
        let prepared =
            json!({"inputs":[{"txid":"a","index":0}],"transaction":{"payload":"original"}});
        journal.record(&original, &prepared)?;
        drop(journal);
        let journal = Journal::open(&path)?;
        assert_eq!(journal.existing(&original)?, Some(prepared.clone()));
        let mut changed = original.clone();
        changed["funding_utxos"] = json!(["b"]);
        changed["stake"]["birth_daa"] = json!("123");
        changed["stake"]["gate"]["outpoint"] = json!({"transactionId":"new-head","index":0});
        assert_eq!(journal.existing(&changed)?, Some(prepared));
        changed["answer"]["values"] = json!(["1.001"]);
        assert!(journal.existing(&changed).is_err());
        let mut wrong_stake = original;
        wrong_stake["stake"]["genesis_author"]["transactionId"] = json!("other");
        assert!(journal.existing(&wrong_stake).is_err());
        Ok(())
    }
    #[test]
    fn interrupted_commit_releases_no_signature_or_semantic_pin() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("journal");
        let mut journal = Journal::open(&path)?;
        let r = request();
        let prepared =
            json!({"inputs":[{"txid":"a","index":0}],"transaction":{"payload":"not-released"}});
        journal.0.execute_batch("CREATE TRIGGER interrupt_commit BEFORE INSERT ON signer_responses BEGIN SELECT RAISE(ABORT,'synthetic crash'); END;")?;
        assert!(journal.record(&r, &prepared).is_err());
        drop(journal);
        let journal = Journal::open(&path)?;
        assert!(journal.existing(&r)?.is_none());
        assert_eq!(
            journal
                .0
                .query_row("SELECT count(*) FROM signer_inputs", [], |row| row
                    .get::<_, i64>(0))?,
            0
        );
        Ok(())
    }
    #[test]
    fn input_audit_is_not_a_permanent_reservation_and_manual_amount_can_change() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut journal = Journal::open(&temp.path().join("journal"))?;
        let prepared = json!({"inputs":[{"txid":"a","index":0}]});
        journal.record(
            &json!({"operation":"attested-register","amount_raw":"7000"}),
            &prepared,
        )?;
        journal.record(
            &json!({"operation":"attested-register","amount_raw":"14000"}),
            &prepared,
        )?;
        Ok(())
    }
    #[test]
    fn reorg_can_repair_only_first_birth_with_exactly_the_same_financial_inputs() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut journal = Journal::open(&temp.path().join("journal"))?;
        let mut r = request();
        r["stake"]["gate"]["outpoint"] = json!({"transactionId":"gate","index":0});
        r["stake"]["gate"]["utxoEntry"]["blockDaaScore"] = json!("100");
        r["stake"]["token"] = json!({"outpoint":{"transactionId":"gate","index":1},"utxoEntry":{"blockDaaScore":"100"}});
        r["funding_utxos"] = json!([{"outpoint":{"transactionId":"fee","index":0}}]);
        let prepared = json!({"inputs":[{"txid":"gate","index":0},{"txid":"gate","index":1},{"txid":"fee","index":0}],"input_utxos":[r["stake"]["gate"],r["stake"]["token"],r["funding_utxos"][0]],"envelope":{"stake":{"gate_birth_daa":0,"origin_daa":100}},"transaction":{"payload":"first-origin100"}});
        journal.record(&r, &prepared)?;
        let mut fee_only = r.clone();
        fee_only["fee_rate_milli"] = json!("2000");
        assert_eq!(journal.existing(&fee_only)?, Some(prepared.clone()));
        let mut repair = r.clone();
        repair["stake"]["gate"]["utxoEntry"]["blockDaaScore"] = json!("101");
        repair["stake"]["token"]["utxoEntry"]["blockDaaScore"] = json!("101");
        assert!(journal.existing(&repair)?.is_none());
        let mut changed = repair.clone();
        changed["funding_utxos"][0]["outpoint"]["transactionId"] = json!("different-funding");
        assert_eq!(journal.existing(&changed)?, Some(prepared.clone()));
        let mut changed = repair.clone();
        changed["stake"]["gate"]["outpoint"]["transactionId"] = json!("new-head");
        assert_eq!(journal.existing(&changed)?, Some(prepared.clone()));
        let mut changed = repair.clone();
        changed["stake"]["birth_daa"] = json!("101");
        assert_eq!(journal.existing(&changed)?, Some(prepared.clone()));
        let mut changed = repair;
        changed["stake"]["token"]["utxoEntry"]["blockDaaScore"] = json!("100");
        assert_eq!(journal.existing(&changed)?, Some(prepared));
        Ok(())
    }
    #[test]
    fn previous_or_unidentified_nonempty_journal_is_never_imported() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("previous.sqlite3");
        let old = Connection::open(&path)?;
        old.execute_batch("CREATE TABLE signer_responses(old TEXT);")?;
        drop(old);
        assert!(Journal::open(&path).is_err());
        let old = Connection::open(&path)?;
        assert_eq!(
            old.query_row("PRAGMA application_id", [], |row| row.get::<_, i64>(0))?,
            0
        );
        assert_eq!(
            old.query_row("SELECT count(*) FROM signer_responses", [], |row| row
                .get::<_, i64>(0))?,
            0
        );
        Ok(())
    }
}
