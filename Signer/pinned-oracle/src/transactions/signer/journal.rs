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
/// Recover a committed public activation after its reply was lost. The Service
/// has already authenticated the peer and live request; this lookup never signs
/// replacement funding or changes the original financial commitment.
fn activation_recovery_matches(
    request: &Value,
    frozen: &Value,
    action_key: &str,
    digest: &str,
) -> Result<bool> {
    if request["operation"] != "fifty-activate" {
        return Ok(false);
    }
    let original: crate::fifty::ActivationRequest =
        serde_json::from_value(frozen["fifty_activation_request"].clone())
            .context("original activation recovery evidence required")?;
    if original.consumer.is_some() {
        return Ok(false);
    }
    let stored = serde_json::json!({
        "operation": "fifty-activate",
        "node_key": request["node_key"],
        "activation": original,
        "fifty_extra_funding": frozen["fifty_extra_funding"]
    });
    let matches_commitment = |candidate: &Value| -> Result<bool> {
        Ok(matches!(semantic(candidate)?, Some((key, hash))
            if key == action_key && hash == digest))
    };
    ensure!(
        matches_commitment(&stored)?,
        "stored activation recovery evidence differs from commitment"
    );
    let extras = extra_funding(&stored)?;
    let mut expected = vec![
        original.job.outpoint,
        original.pledge.outpoint,
        original.token.outpoint,
        original.funding.outpoint,
    ];
    expected.extend(extras.iter().map(|funding| funding.outpoint));
    let identities = frozen["inputs"]
        .as_array()
        .context("stored activation input identities required")?;
    ensure!(
        identities.len() == expected.len() && inputs(frozen)?.len() == expected.len(),
        "stored activation recovery input count differs"
    );
    for (identity, expected) in identities.iter().zip(expected) {
        ensure!(
            text(&identity["txid"])? == expected.transaction_id.to_string()
                && uint(&identity["index"])? == u64::from(expected.index),
            "stored activation recovery input identity differs"
        );
    }
    let mut candidate = request.clone();
    candidate["activation"]["funding"] = stored["activation"]["funding"].clone();
    candidate["fifty_extra_funding"] = stored["fifty_extra_funding"].clone();
    matches_commitment(&candidate)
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
            let mut proof = crate::transactions::native::fifty::proof(point, entry);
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
            let mut proof = crate::transactions::native::fifty::proof(point, entry);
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
        db.execute_batch(concat!(
"PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; CREATE TABLE IF NOT EXISTS ",
"signer_responses(request_hash TEXT PRIMARY KEY, intent_hash TEXT NOT NULL, response TEXT NOT NULL); CREATE ",
"TABLE IF NOT EXISTS signer_inputs(outpoint TEXT NOT NULL, intent_hash TEXT NOT NULL, PRIMARY ",
"KEY(outpoint,intent_hash)); CREATE TABLE IF NOT EXISTS signer_semantics(action_key TEXT PRIMARY KEY, ",
"semantic_hash TEXT NOT NULL, intent_hash TEXT NOT NULL, response TEXT NOT NULL);"
))?;
        Ok(Self(db))
    }
    pub fn existing(&self, request: &Value) -> Result<Option<Value>> {
        super::policy::authorize(0, 0, text(&request["operation"])?)?;
        // Service::request authenticates the pinned StakeV5/Fifty2/Fifty3 job before this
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
            && let Some((old,old_intent,response))=self.0.query_row("SELECT semantic_hash,intent_hash,response FROM signer_semantics WHERE action_key=?1",[&key],|row|Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?))).optional()? {
                let frozen:Value=serde_json::from_str(&response)?;
                if old != digest {
                    ensure!(activation_recovery_matches(request, &frozen, &key, &old)?,
                        "conflicting statement for the same job round");
                    return Ok(Some(frozen));
                }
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
            transaction.execute(concat!(
"INSERT INTO signer_semantics(action_key,semantic_hash,intent_hash,response) VALUES(?1,?2,?3,?4) ON ",
"CONFLICT(action_key) DO UPDATE SET intent_hash=excluded.intent_hash,response=excluded.response"
),params![key,digest,intent_hash,serde_json::to_string(prepared)?])?;
        }
        transaction.commit()?;
        Ok(())
    }
}
