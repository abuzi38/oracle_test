//! Offline evidence queue only. This module has no signer access. A queued
//! proof never authorizes spending: recheck the selected chain and live UTXO
//! independently before any later use. Job disappearance is not finality.
use crate::{
    acceptance::verify_signer_acceptance, signer_ipc::AcceptedProof, store::ConfirmedIntent,
};
use anyhow::{Context, Result, ensure};
use kaspa_consensus_core::tx::Transaction;
use oracle_node::{
    chain::rpc::Rpc,
    fifty::{ChainCell, Origin, adapter_for_cell},
};
use rusqlite::{Connection, params};
use serde_json::json;
use sha2::{Digest, Sha256};

#[derive(Default)]
pub struct Policy {
    // Capture the synchronized activation DAA once, before the first eligible
    // receipt. Zero disables the queue; never reconstruct it from old jobs.
    pub activation_daa: u64,
    pub fee_ceiling: u64,
}
pub struct Evidence<'a> {
    pub receipt: &'a ConfirmedIntent,
    pub admission: &'a ConfirmedIntent,
    pub before: &'a ChainCell,
    pub origin: &'a Origin,
    pub closing_transaction: &'a Transaction,
    pub closing_block: &'a str,
}
fn eligible(policy: &Policy, receipt: u64, admission: u64, phase: u8, close: u64) -> Result<()> {
    ensure!(
        policy.activation_daa > 0 && (1..=15_000_000).contains(&policy.fee_ceiling),
        "reclaim disabled or invalid fee ceiling"
    );
    ensure!(
        receipt > policy.activation_daa && admission >= receipt && close >= admission,
        "outside reclaim window"
    );
    // 2 = full, 3 = finalized without answers, 4 = finalized with answers.
    ensure!(phase == 4, "no final job with admitted answers");
    Ok(())
}

pub fn archive(
    db: &mut Connection,
    rpc: &dyn Rpc,
    policy: &Policy,
    e: &Evidence<'_>,
) -> Result<bool> {
    let (r, a) = (&e.receipt.intent, &e.admission.intent);
    let (rp, ap) = (&e.receipt.proof, &e.admission.proof);
    ensure!(
        policy.activation_daa > 0
            && rp.acceptance_daa_score > policy.activation_daa
            && (1..=15_000_000).contains(&policy.fee_ceiling),
        "reclaim disabled, historical receipt or invalid fee ceiling"
    );
    ensure!(
        r.operation == "receipt"
            && a.operation == "admit"
            && r.job_id == a.job_id
            && a.node_key == r.node_key
            && ap.reward_sompi > 0,
        "receipt/admission mismatch"
    );
    for intent in [r, a] {
        let tx: Transaction =
            oracle_node::chain::rpc::to_native_transaction(&intent.unsigned_transaction)?
                .try_into()?;
        ensure!(
            tx.id().to_string() == intent.txid,
            "journal transaction body differs from accepted ID"
        );
    }
    let consumed = &a.unsigned_transaction["inputs"][3]["previousOutpoint"];
    let receipt = &r.unsigned_transaction["outputs"][2];
    let carrier = &a.unsigned_transaction["outputs"][3];
    let stake = carrier["covenant"]["covenantId"]
        .as_str()
        .context("missing receipt stake")?;
    ensure!(
        consumed["transactionId"] == r.txid
            && consumed["index"] == 2
            && carrier["covenant"]["authorizingInput"] == 3
            && receipt["covenant"]["covenantId"] == stake
            && carrier["amount"] == "50000000"
            && receipt["amount"] == carrier["amount"]
            && receipt["scriptPublicKey"].is_object()
            && receipt["scriptPublicKey"] == carrier["scriptPublicKey"]
            && a.unsigned_transaction["outputs"][2]["covenant"]["covenantId"] == a.job_id,
        "receipt transition differs"
    );
    let mut tx = e.closing_transaction.clone();
    tx.finalize();
    ensure!(
        tx.inputs
            .first()
            .is_some_and(|i| i.previous_outpoint == e.before.outpoint)
            && e.before.id()?.to_string() == a.job_id,
        "closure spends a different job"
    );
    let adapter = adapter_for_cell(e.before)?;
    adapter.validate_job_origin(e.before, e.origin)?;
    let previous = adapter.validate_job(e.before)?;
    let reward = adapter.reward(e.before)?;
    let payment = &a.unsigned_transaction["outputs"][4];
    ensure!(
        ap.reward_sompi == reward
            && payment["amount"] == reward.to_string()
            && payment["scriptPublicKey"]["scriptPublicKey"] == format!("20{}ac", a.node_key)
            && payment["covenant"].is_null(),
        "admission payment mismatch"
    );
    ensure!(
        (1..=2).contains(&previous.phase)
            && previous.network == oracle_node::governance::network_id("kaspa-mainnet"),
        "not an active mainnet job"
    );
    let id = tx.id().to_string();
    let accept = |txid: &str, block: &str| -> Result<u64> {
        Ok(verify_signer_acceptance(
            rpc,
            txid,
            &AcceptedProof {
                txid: txid.into(),
                accepting_block: block.into(),
                fee_sompi: 0,
            },
        )?
        .acceptance_daa_score)
    };
    ensure!(
        accept(&r.txid, &rp.accepting_block)? == rp.acceptance_daa_score
            && accept(&a.txid, &ap.accepting_block)? == ap.acceptance_daa_score,
        "receipt or admission orphaned"
    );
    let close = accept(&id, e.closing_block)?;
    let after = adapter
        .derive_job_successor(e.before, &tx, close)?
        .context("no authenticated closure")?;
    adapter.validate_job_origin(&after, e.origin)?;
    let view = adapter.validate_job(&after)?;
    eligible(
        policy,
        rp.acceptance_daa_score,
        ap.acceptance_daa_score,
        view.phase,
        close,
    )?;
    ensure!(
        after.id()? == e.before.id()?
            && view.records == previous.records
            && view.records.iter().any(|row| row.len() == 121
                && hex::encode(&row[..32]) == a.node_key
                && hex::encode(&row[32..64]) == stake),
        "final journal lacks this admission"
    );
    let bytes = serde_json::to_vec(&json!({
        "receipt":r,"receipt_block":rp.accepting_block,"receipt_daa":rp.acceptance_daa_score,
        "admission":a,"admission_block":ap.accepting_block,"admission_daa":ap.acceptance_daa_score,
        "before":e.before,"origin":e.origin,"closure":tx,"close_block":e.closing_block,"close_daa":close,
        "activation_daa":policy.activation_daa,"fee_ceiling":policy.fee_ceiling
    }))?;
    persist_checked(db, &a.txid, &bytes, |old| {
        crate::recovery::accepting_block_orphaned(rpc, old)
    })
}

// A separate private evidence database, never the wallet or intent journal.

// Only archive() calls this in production after native origin, membership,
// amount, ownership and current selected-chain verification. Keep every
// independently verified close anchor without rewriting prior evidence.
fn persist_checked(
    db: &mut Connection,
    admission: &str,
    bytes: &[u8],
    orphaned: impl FnOnce(&str) -> Result<bool>,
) -> Result<bool> {
    ensure!(bytes.len() <= 4 * 1024 * 1024, "oversized proof");
    db.pragma_update(None, "synchronous", "FULL")?;
    let t = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    t.execute_batch("CREATE TABLE IF NOT EXISTS reclaim_proofs(admission TEXT PRIMARY KEY, evidence BLOB NOT NULL, digest BLOB NOT NULL)")?;
    let digest = Sha256::digest(bytes).to_vec();
    let inserted = t.execute(
        "INSERT INTO reclaim_proofs VALUES(?,?,?) ON CONFLICT(admission) DO NOTHING",
        params![admission, bytes, digest],
    )?;
    let (data, hash): (Vec<u8>, Vec<u8>) = t.query_row(
        "SELECT evidence,digest FROM reclaim_proofs WHERE admission=?",
        [admission],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    ensure!(
        hash == Sha256::digest(&data).to_vec(),
        "damaged reclaim evidence"
    );
    if data != bytes {
        let mut old: serde_json::Value = serde_json::from_slice(&data)?;
        let current: serde_json::Value = serde_json::from_slice(bytes)?;
        let prior = old["close_block"]
            .as_str()
            .context("missing original block")?
            .to_owned();
        let new = current["close_block"]
            .as_str()
            .context("missing new block")?;
        ensure!(
            prior != new
                && new.len() == 64
                && hex::decode(new).is_ok()
                && current["close_daa"].as_u64().is_some_and(|v| v > 0),
            "invalid close anchor transition"
        );
        old["close_block"] = current["close_block"].clone();
        old["close_daa"] = current["close_daa"].clone();
        ensure!(old == current, "immutable reclaim evidence changed");
        t.execute_batch("CREATE TABLE IF NOT EXISTS reclaim_reanchors(admission TEXT NOT NULL, block TEXT NOT NULL, evidence BLOB NOT NULL, digest BLOB NOT NULL,PRIMARY KEY(admission,block))")?;
        let known: bool = t.query_row(
            "SELECT EXISTS(SELECT 1 FROM reclaim_reanchors WHERE admission=? AND block=?)",
            params![admission, new],
            |r| r.get(0),
        )?;
        if !known {
            ensure!(orphaned(&prior)?, "original close block is still selected");
            t.execute(
                "INSERT INTO reclaim_reanchors VALUES(?,?,?,?)",
                params![admission, new, bytes, digest],
            )?;
        }
        let matches: bool = t.query_row(
            "SELECT evidence=? AND digest=? FROM reclaim_reanchors WHERE admission=? AND block=?",
            params![bytes, digest, admission, new],
            |r| r.get(0),
        )?;
        ensure!(matches, "damaged re-anchored evidence");
        t.commit()?;
        return Ok(!known);
    }
    t.commit()?;
    Ok(inserted == 1)
}
