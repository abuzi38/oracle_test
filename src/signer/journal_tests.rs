use super::*;
use serde_json::json;
#[test]
fn public_activation_repair_only_changes_acceptance_daa_and_recovers_old_variant() -> Result<()> {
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
            outpoint: TransactionOutpoint::new(kaspa_consensus_core::Hash::from_bytes([9; 32]), 0),
            utxo: UtxoEntry::new(100_000_000, script.clone(), 50, false, None),
            change_script: script,
            fee: 10_000,
        },
    };
    let request = |r: &ActivationRequest| json!({"operation":"fifty-activate","node_key":"02".repeat(32),"activation":r});
    let prepared = |r: &ActivationRequest, label: &str| {
        json!({
        "inputs":[
        {
        "txid":r.job.outpoint.transaction_id.to_string(),
        "index":0
        },
        {
        "txid":r.pledge.outpoint.transaction_id.to_string(),
        "index":1
        },
        {
        "txid":r.token.outpoint.transaction_id.to_string(),
        "index":2
        },
        {
        "txid":r.funding.outpoint.transaction_id.to_string(),
        "index":0
        }
        ],
        "input_utxos":[
        crate::wallet::native::fifty::proof(&r.job.outpoint,
        &r.job.utxo),
        crate::wallet::native::fifty::proof(&r.pledge.outpoint,
        &r.pledge.utxo),
        crate::wallet::native::fifty::proof(&r.token.outpoint,
        &r.token.utxo),
        crate::wallet::native::fifty::proof(&r.funding.outpoint,
        &r.funding.utxo)
        ],
        "transaction":label
        })
    };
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
            outpoint: TransactionOutpoint::new(kaspa_consensus_core::Hash::from_bytes([9; 32]), 0),
            utxo: UtxoEntry::new(100_000_000, script.clone(), 50, false, None),
            change_script: script,
            fee: 10_000,
        },
    };
    let request = |r: &ReceiptRequest| json!({"operation":"fifty-receipt","node_key":"02".repeat(32),"receipt":r,"max_fee_sompi":"25000000"});
    let prepared = |r: &ReceiptRequest, label: &str| {
        json!({
        "inputs":[
        {
        "txid":r.stake.outpoint.transaction_id.to_string(),
        "index":0
        },
        {
        "txid":r.token.outpoint.transaction_id.to_string(),
        "index":1
        },
        {
        "txid":r.funding.outpoint.transaction_id.to_string(),
        "index":0
        }
        ],
        "input_utxos":[
        crate::wallet::native::fifty::proof(&r.stake.outpoint,
        &r.stake.utxo),
        crate::wallet::native::fifty::proof(&r.token.outpoint,
        &r.token.utxo),
        crate::wallet::native::fifty::proof(&r.funding.outpoint,
        &r.funding.utxo)
        ],
        "fifty_origin":{
        "gate_birth_daa":0,
        "origin_daa":r.stake.utxo.block_daa_score,
        "job_origin":r.job_origin,
        "stake_origin":r.stake_origin,
        "stake_id":r.stake.id().unwrap().to_string()
        },
        "transaction":label
        })
    };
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
    let prepared = json!({"inputs":[{"txid":"07".repeat(32),"index":0}],"transaction":"frozen"});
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
    let frozen = json!({
    "inputs":[
    {
    "txid":"01".repeat(32),
    "index":0
    },
    {
    "txid":"02".repeat(32),
    "index":1
    },
    {
    "txid":"07".repeat(32),
    "index":0
    }
    ],
    "transaction":"frozen-admission"
    });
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
    let prepared = json!({"txid":"11".repeat(32),"inputs":[{"txid":"22".repeat(32),"index":0}]});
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

#[test]
fn full_signer_database_rolls_back_every_record_before_recovery() -> Result<()> {
    let mut journal = Journal::open(Path::new(":memory:"))?;
    let pages: i64 = journal.0.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    journal.0.pragma_update(None, "max_page_count", pages)?;
    let request = json!({"operation":"send-kas","node_key":"public-fixture"});
    let prepared = json!({"inputs":[{"txid":"fixture-input","index":0}],"transaction":{"payload":"x".repeat(256 * 1024)}});
    let error = journal.record(&request, &prepared).unwrap_err();
    assert!(
        matches!(error.downcast_ref::<rusqlite::Error>(), Some(rusqlite::Error::SqliteFailure(code, _)) if code.code == rusqlite::ErrorCode::DiskFull)
    );
    assert!(journal.0.is_autocommit());
    assert!(journal.existing(&request)?.is_none());
    assert_eq!(
        journal
            .0
            .query_row("SELECT count(*) FROM signer_inputs", [], |r| r
                .get::<_, i64>(0))?,
        0
    );
    journal
        .0
        .pragma_update(None, "max_page_count", pages + 128)?;
    journal.record(&request, &prepared)?;
    assert_eq!(journal.existing(&request)?, Some(prepared));
    Ok(())
}

#[test]
fn busy_signer_database_preserves_history_and_recovers_after_writer_release() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("synthetic-signer.sqlite3");
    let mut journal = Journal::open(&path)?;
    journal
        .0
        .busy_timeout(std::time::Duration::from_millis(10))?;
    let blocker = Connection::open(&path)?;
    blocker.execute_batch("BEGIN IMMEDIATE")?;
    let request = json!({"operation":"send-kas","node_key":"public-fixture"});
    let prepared = json!({"inputs":[{"txid":"fixture-input","index":0}],"transaction":{}});
    let error = journal.record(&request, &prepared).unwrap_err();
    assert!(
        matches!(error.downcast_ref::<rusqlite::Error>(), Some(rusqlite::Error::SqliteFailure(code, _)) if code.code == rusqlite::ErrorCode::DatabaseBusy)
    );
    assert!(journal.0.is_autocommit());
    assert!(journal.existing(&request)?.is_none());
    blocker.execute_batch("ROLLBACK")?;
    journal.record(&request, &prepared)?;
    assert_eq!(journal.existing(&request)?, Some(prepared));
    Ok(())
}
