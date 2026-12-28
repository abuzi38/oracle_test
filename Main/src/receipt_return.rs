//! Dedicated administrator pass. Never runs as part of the answering loop.
//! The proof DB belongs to the administrator; the worker's journal only
//! coordinates permanent funding reservations and transaction status.
use crate::{
    acceptance::verify_signer_acceptance,
    config::Config,
    preparation::recommended_fee_milli,
    reclaim::{Evidence, Policy, archive},
    recovery::find_accepted,
    signer_ipc::SignerClient,
    store::Store,
};
use anyhow::{Context, Result, ensure};
use argent_runtime::ArtifactValue;
use kaspa_consensus_core::tx::Transaction;
use oracle_node::{
    chain::{
        contracts,
        rpc::{self, Rpc},
    },
    fifty, stake_v5,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{os::unix::fs::MetadataExt, path::PathBuf, time::Duration};

const FEE_LIMIT: u64 = 15_000_000;

fn synchronized(rpc: &dyn Rpc) -> Result<u64> {
    let info = rpc.call("getInfo", &json!({}))?;
    let dag = rpc.call("getBlockDagInfo", &json!({}))?;
    ensure!(
        info["isSynced"] == true
            && info["isUtxoIndexed"] == true
            && dag["networkName"] == "kaspa-mainnet",
        "synchronized indexed mainnet required"
    );
    let daa = &dag["virtualDaaScore"];
    daa.as_u64()
        .or_else(|| daa.as_str()?.parse().ok())
        .filter(|v| *v > 0)
        .context("missing DAA")
}

fn activate(db: &mut Connection, node: &str, now: u64) -> Result<u64> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS reclaim_activation(k INTEGER PRIMARY KEY CHECK(k=1), node TEXT NOT NULL, daa INTEGER NOT NULL CHECK(daa>0));
        CREATE TABLE IF NOT EXISTS reclaim_sent(admission TEXT PRIMARY KEY, txid TEXT NOT NULL UNIQUE, fee INTEGER NOT NULL, anchor TEXT NOT NULL, accepted TEXT)")?;
    tx.execute(
        "INSERT OR IGNORE INTO reclaim_activation VALUES(1,?,?)",
        params![node, now],
    )?;
    let (owner, start): (String, u64) = tx.query_row(
        "SELECT node,daa FROM reclaim_activation WHERE k=1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    ensure!(
        owner == node && start > 0 && start <= now,
        "invalid receipt activation"
    );
    tx.commit()?;
    Ok(start)
}

fn live(rpc: &dyn Rpc, txid: &str, index: u32, output: &Value) -> Result<Value> {
    let script = hex::decode(
        output["scriptPublicKey"]["scriptPublicKey"]
            .as_str()
            .context("missing script")?,
    )?;
    let answer = rpc.call(
        "getUtxosByAddresses",
        &json!({"addresses":[contracts::address(&script)?]}),
    )?;
    let rows = answer["entries"].as_array().context("missing UTXOs")?;
    ensure!(rows.len() <= 10_000, "oversized UTXO reply");
    let mut found = rows
        .iter()
        .filter(|r| r["outpoint"]["transactionId"] == txid && r["outpoint"]["index"] == index);
    let r = found
        .next()
        .context("receipt or paired reward no longer live")?;
    let u = &r["utxoEntry"];
    ensure!(
        found.next().is_none()
            && u["scriptPublicKey"] == output["scriptPublicKey"]
            && u["amount"] == output["amount"]
            && u["covenantId"] == output["covenant"]["covenantId"]
            && u["isCoinbase"] == false,
        "unexpected receipt or funding UTXO"
    );
    Ok(json!({"outpoint":r["outpoint"],"utxoEntry":u}))
}

fn request(config: &Config, rpc: &dyn Rpc, e: &Evidence<'_>, limit: u64) -> Result<Value> {
    let a = &e.admission.intent;
    let outputs = &a.unsigned_transaction["outputs"];
    let receipt = live(rpc, &a.txid, 3, &outputs[3])?;
    let reward = live(rpc, &a.txid, 4, &outputs[4])?;
    let view = fifty::adapter_for_cell(e.before)?.validate_job(e.before)?;
    let row = view
        .records
        .iter()
        .find(|r| {
            r.len() == 121
                && hex::encode(&r[..32]) == config.node_key
                && hex::encode(&r[32..64]) == receipt["utxoEntry"]["covenantId"]
        })
        .context("own admission missing")?;
    let mut identity = config.stake_descriptor.clone();
    identity["amount_raw"] = json!(u64::from_le_bytes(row[64..72].try_into()?).to_string());
    identity["birth_daa"] = json!(u64::from_le_bytes(row[72..80].try_into()?).to_string());
    let stake = stake_v5::builder::stake_from_descriptor(&identity)?;
    let mut state = stake.to_state()?;
    let job = e.before.id()?.as_bytes();
    let payload = fifty::answer_payload(&view.network, &job, &stake.node, row[80..].try_into()?);
    state.insert("receipt".into(), ArtifactValue::Bool(true));
    state.insert("jobId".into(), ArtifactValue::Bytes(job.to_vec()));
    state.insert(
        "answerHash".into(),
        ArtifactValue::Bytes(Sha256::digest(payload).to_vec()),
    );
    state.insert("round".into(), ArtifactValue::Bytes(vec![0; 8]));
    let fee_rate = recommended_fee_milli(&rpc.call("getFeeEstimate", &json!({}))?)?;
    Ok(
        json!({"stake":identity,"network_id":hex::encode(view.network),"receipt":{"state":state,"utxo":receipt},
       "funding_utxos":[reward],"max_fee_sompi":limit.to_string(),"fee_rate_milli":fee_rate.to_string()}),
    )
}

// Serialize against the answer worker. Even uncertain submissions keep their
// reservation. A second administrator process cannot send the same item.
fn reserve(db: &mut Connection, admission: &str, id: &str, fee: u64, anchor: &str) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let funding = format!("{admission}:4");
    let taken:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM reservations WHERE outpoint=?1 UNION SELECT 1 FROM released_reservations WHERE outpoint=?1)",[&funding],|r|r.get(0))?;
    ensure!(!taken, "reward is already reserved");
    tx.execute(
        "INSERT INTO receipt_returns(admission,funding,txid,fee,anchor) VALUES(?,?,?,?,?)",
        params![admission, funding, id, fee, anchor],
    )?;
    tx.commit()?;
    Ok(())
}

fn confirm(proofs: &Connection, db: &Connection, id: &str, block: &str) -> Result<()> {
    ensure!(
        db.execute(
            "UPDATE receipt_returns SET accepted=? WHERE txid=?",
            params![block, id]
        )? == 1,
        "missing reservation"
    );
    ensure!(
        proofs.execute(
            "UPDATE reclaim_sent SET accepted=? WHERE txid=?",
            params![block, id]
        )? == 1,
        "missing reclaim journal"
    );
    Ok(())
}

fn reconcile(proofs: &Connection, db: &Connection, rpc: &dyn Rpc) -> Result<()> {
    let mut stmt = proofs.prepare("SELECT txid,anchor FROM reclaim_sent WHERE accepted IS NULL")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (id, anchor) = row?;
        let accepted = find_accepted(rpc, &anchor, &id)?
            .context("previous reclaim unresolved; never resend")?;
        confirm(proofs, db, &id, &accepted.accepting_block)?;
    }
    Ok(())
}

pub fn run(config: &Config) -> Result<Value> {
    ensure!(
        std::env::var("ORACLE_RECLAIM_ADMIN").as_deref() == Ok("1"),
        "automatic reclaim disabled"
    );
    let dir = PathBuf::from(std::env::var("ORACLE_RECLAIM_PROOFS")?);
    let meta = dir.symlink_metadata()?;
    ensure!(
        dir.is_absolute()
            && meta.is_dir()
            && meta.mode() & 0o077 == 0
            && meta.uid() == std::fs::metadata("/proc/self")?.uid(),
        "private administrator archive required"
    );
    let rpc = rpc::shared_with_response_limit(&config.rpc_address, 32 * 1024 * 1024)?;
    let rpc = rpc.as_ref();
    let now = synchronized(rpc)?;
    let client = SignerClient::new(
        config.signer_socket.clone(),
        Duration::from_secs(150),
        4 * 1024 * 1024,
    )?;
    client.identity(&config.node_key)?;
    let mut proofs = Connection::open_with_flags(
        dir.join("receipt-proofs.sqlite"),
        OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    proofs.execute_batch("PRAGMA journal_mode=WAL;PRAGMA synchronous=FULL;")?;
    let start = activate(&mut proofs, &config.node_key, now)?;
    let policy = Policy {
        activation_daa: start,
        fee_ceiling: config.max_fee_sompi.min(FEE_LIMIT),
    };
    let index = Connection::open_with_flags(
        &config.indexer_db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    let mut db = Connection::open_with_flags(
        &config.journal_db,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch("PRAGMA synchronous=FULL;PRAGMA trusted_schema=OFF;")?;
    reconcile(&proofs, &db, rpc)?;
    if start == now {
        return Ok(json!({"activation_daa":start,"submitted":false}));
    }
    let journal = Store::open(&config.journal_db)?;
    if journal.has_unresolved()? {
        return Ok(json!({"submitted":false,"deferred":"pending oracle action"}));
    }
    let mut stmt = index.prepare(
        "SELECT id,anchor,value FROM receipt_closures WHERE phase=4 ORDER BY rowid DESC LIMIT 128",
    )?;
    for row in stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (job, block, data) = row?;
        let admission:Option<String>=db.query_row("SELECT txid FROM intents i WHERE job_id=? AND operation='admit' AND status='confirmed' AND acceptance_daa>? AND node_key=? AND NOT EXISTS(SELECT 1 FROM receipt_returns WHERE admission=i.txid)",params![job,start,config.node_key],|r|r.get(0)).optional()?;
        let Some(admission) = admission else { continue };
        if proofs.query_row(
            "SELECT EXISTS(SELECT 1 FROM reclaim_sent WHERE admission=?)",
            [&admission],
            |r| r.get::<_, bool>(0),
        )? {
            continue;
        }
        let a = journal.for_reclaim(&admission)?;
        let r = journal.for_reclaim(
            a.intent.unsigned_transaction["inputs"][3]["previousOutpoint"]["transactionId"]
                .as_str()
                .context("missing receipt ID")?,
        )?;
        if r.proof.acceptance_daa_score <= start {
            continue;
        }
        let data: Value = serde_json::from_str(&data)?;
        // Avoid quoting against a tip that is still moving. The complete
        // selected-chain check still runs before both quote and submission.
        if now.saturating_sub(data["daa"].as_u64().context("closure DAA missing")?) < 30 {
            continue;
        }
        let mut tx: Transaction = serde_json::from_value(data["transaction"].clone())?;
        tx.finalize();
        let e = Evidence {
            receipt: &r,
            admission: &a,
            before: &serde_json::from_value(data["before"].clone())?,
            origin: &serde_json::from_value(data["origin"].clone())?,
            closing_transaction: &tx,
            closing_block: &block,
        };
        archive(&mut proofs, rpc, &policy, &e)?;
        let prepared = request(config, rpc, &e, policy.fee_ceiling)?;
        let (id, fee) = client.quote_return(&prepared)?;
        ensure!(
            (1..=policy.fee_ceiling).contains(&fee),
            "invalid reclaim fee"
        );
        synchronized(rpc)?;
        archive(&mut proofs, rpc, &policy, &e)?;
        let tip = rpc.call("getSelectedTipHash", &json!({}))?;
        let anchor = tip["selectedTipHash"]
            .as_str()
            .context("no reclaim anchor")?;
        ensure!(
            anchor.len() == 64 && hex::decode(anchor)?.len() == 32,
            "invalid reclaim anchor"
        );
        reserve(&mut db, &admission, &id, fee, anchor)?;
        proofs.execute(
            "INSERT INTO reclaim_sent(admission,txid,fee,anchor) VALUES(?,?,?,?)",
            params![admission, id, fee, anchor],
        )?;
        let signed = client.submit_return(&prepared, &id, fee)?;
        let accepted = verify_signer_acceptance(rpc, &id, &signed)?;
        confirm(&proofs, &db, &id, &accepted.accepting_block)?;
        return Ok(json!({"submitted":true,"txid":id,"fee_sompi":fee}));
    }
    Ok(json!({"submitted":false,"activation_daa":start}))
}
