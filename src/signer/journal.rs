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
    Ok(None)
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
    Ok(false)
}
impl Journal {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        let application: i64 = db.query_row("PRAGMA application_id", [], |row| row.get(0))?;
        let populated:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%')",[],|row|row.get(0))?;
        ensure!(
            application == 0x4f535134 || (application == 0 && !populated),
            "compatible_signer_journal_required_keep_existing_history"
        );
        db.execute_batch("PRAGMA application_id=1330860340;")?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; CREATE TABLE IF NOT EXISTS signer_responses(request_hash TEXT PRIMARY KEY, intent_hash TEXT NOT NULL, response TEXT NOT NULL); CREATE TABLE IF NOT EXISTS signer_inputs(outpoint TEXT NOT NULL, intent_hash TEXT NOT NULL, PRIMARY KEY(outpoint,intent_hash)); CREATE TABLE IF NOT EXISTS signer_semantics(action_key TEXT PRIMARY KEY, semantic_hash TEXT NOT NULL, intent_hash TEXT NOT NULL, response TEXT NOT NULL);")?;
        Ok(Self(db))
    }
    pub fn existing(&self, request: &Value) -> Result<Option<Value>> {
        super::policy::authorize(0, 0, text(&request["operation"])?)?;
        // Service::request authenticates the pinned V5/Fifty2 job before this
        // cache lookup. Journal independently denies removed operations here.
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
                if matches!(text(&request["operation"])?,"stake-v5-reclaim") && old_intent==intent(request)? { return Ok(None); }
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
    #[test]
    fn legacy_cached_response_is_preserved_but_never_returned() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("signer-attested-v4.sqlite3");
        let mut journal = Journal::open(&path)?;
        let request = json!({"operation":"attested-answer","node_key":"historical"});
        let prepared =
            json!({"txid":"11".repeat(32),"inputs":[{"txid":"22".repeat(32),"index":0}]});
        // Recreate a historical committed cache entry, without authorizing signing.
        journal.record(&request, &prepared)?;
        assert!(journal.existing(&request).is_err());
        let db = Connection::open(path)?;
        let count: i64 = db.query_row("SELECT count(*) FROM signer_responses", [], |r| r.get(0))?;
        assert_eq!(count, 1);
        assert_eq!(
            db.query_row("SELECT count(*) FROM signer_inputs", [], |r| r
                .get::<_, i64>(0))?,
            1
        );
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
