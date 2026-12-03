//! Genuine pinned native VM tests on synthetic UTXOs/public fixture keys only.
#[path = "support/job_governance/mod.rs"]
mod fixture;
#[path = "fifty_v2_support/lab.rs"]
mod lab;
mod evidence {
    pub fn pass(
        _: &str,
        tx: &mut kaspa_consensus_core::tx::Transaction,
        entries: &[kaspa_consensus_core::tx::UtxoEntry],
        daa: u64,
    ) -> anyhow::Result<u64> {
        Ok(super::fixture::execute_at_daa(tx, entries, daa)?.1)
    }
}
use anyhow::{Context, Result};
use argent_runtime::{CovenantOutput, state};
use fixture::{key, p2pk, public, signature};
use kaspa_consensus_core::tx::{Transaction, UtxoEntry};
use oracle_node::fifty::*;
fn funding(tag: u8, amount: u64) -> FundingInput {
    FundingInput {
        outpoint: lab::tagged_point(1900, tag, 0),
        utxo: UtxoEntry::new(amount, p2pk(&public(&key(7))), lab::BIRTH - 1, false, None),
        change_script: p2pk(&public(&key(7))),
        fee: lab::FEE,
    }
}
fn cell(actor: &str, state: State, output: &CovenantOutput) -> ChainCell {
    ChainCell {
        actor: actor.into(),
        state,
        outpoint: output.outpoint,
        utxo: output.utxo.clone(),
    }
}
type SignedFixture = (Transaction, Vec<UtxoEntry>, Vec<(u32, String, State)>);

fn signed(mut p: PreparedTransaction, node: Option<&secp256k1::Keypair>) -> Result<SignedFixture> {
    p.prepare_for_signing()?;
    let mut sigs = std::collections::BTreeMap::new();
    let owner = key(7);
    for &i in &p.signature_slots {
        let k = if i + 1 == p.entries.len() {
            &owner
        } else {
            node.unwrap_or(&owner)
        };
        sigs.insert(i, signature(&p.transaction, &p.entries, i, k));
    }
    let tx = p.complete_signatures(&sigs)?;
    let mut measured = tx.clone();
    argent_runtime::execute_transaction_with_covenants(&mut measured, p.entries.clone())?;
    for (frozen, m) in tx.inputs.iter().zip(&measured.inputs) {
        assert!(
            frozen.compute_commit.compute_budget().unwrap_or_default()
                >= m.compute_commit.compute_budget().unwrap_or_default(),
            "frozen budget {:?} < measured {:?}",
            frozen.compute_commit,
            m.compute_commit
        );
    }
    if std::env::var_os("ORACLE_STAKE_FEE_PROFILE").is_some()
        && p.next_states.iter().any(|(_, a, _)| a == STAKE)
    {
        eprintln!(
            "V5_BUDGET frozen={:?} measured={:?} admission={}",
            tx.inputs
                .iter()
                .map(|i| i.compute_commit.compute_budget().unwrap_or_default())
                .collect::<Vec<_>>(),
            measured
                .inputs
                .iter()
                .map(|i| i.compute_commit.compute_budget().unwrap_or_default())
                .collect::<Vec<_>>(),
            p.next_states.iter().any(|(i, a, _)| *i == 3 && a == STAKE)
        );
    }
    Ok((tx, p.entries, p.next_states))
}
fn outputs(
    tx: &Transaction,
    states: Vec<(u32, String, State)>,
    daa: u64,
) -> Result<Vec<ChainCell>> {
    states
        .into_iter()
        .map(|(i, a, s)| ChainCell::from_tx(tx, i, daa, a, s))
        .collect()
}
#[test]
fn exact_codec_rejects_rounding_and_noncanonical_values() -> Result<()> {
    assert_eq!(parse_decimal("1.2300")?, parse_decimal("123e-2")?);
    assert_eq!(parse_decimal("-0e9999999999")?, [0; 41]);
    assert!(parse_decimal(" 1").is_err());
    assert!(parse_decimal("01").is_err());
    assert!(parse_decimal(&format!("1{}1", "2".repeat(63))).is_err());
    assert!(parse_decimal("1e1000001").is_err());
    let mut d = parse_decimal("-2e-1000000")?;
    d[9] = 0;
    d[16] = 128;
    assert!(validate_decimal(&d).is_err());
    Ok(())
}
#[test]
fn real_wallet_job_receipt_admission_reward_and_atomic_refund() -> Result<()> {
    lifecycle(1, false)
}
#[test]
fn full_fifty_contract_job_with_atomic_consumer_refund() -> Result<()> {
    lifecycle(50, true)
}
#[test]
fn contract_transport_discovery_and_early_owner_finalize() -> Result<()> {
    lifecycle(1, true)
}
#[test]
fn empty_wallet_job_atomic_refund() -> Result<()> {
    lifecycle(0, false)
}
#[test]
fn public_activation_with_unbound_consumer_owner_finalize() -> Result<()> {
    lifecycle(0, true)
}
fn lifecycle(answer_count: u16, contract: bool) -> Result<()> {
    let adapter = oracle_node::fifty_v2::embedded()?;
    let lab = lab::Lab::new()?;
    let network = oracle_node::governance::network_id("kaspa-mainnet");
    let mut stakes = Vec::new();
    for node in 1..=answer_count.max(1) {
        stakes.push(lab.register_at_network(
            node,
            false,
            7,
            STAKE_ATOMS * (1 + node as i64 % 3),
            8,
            0,
            lab::BIRTH,
            network.to_vec(),
        )?);
    }
    let stake = stakes.remove(0);
    let token_state = state! {amount:PLEDGE_ATOMS+100000000,owner:public(&key(7)),owner_scheme:0u8,borrow_scheme:0u8,borrow_guard:vec![0;32],extension_commitment:vec![0;32]};
    let token = ChainCell {
        actor: TOKEN_ACTOR.into(),
        state: token_state.clone(),
        outpoint: lab::tagged_point(1900, 1, 1),
        utxo: adapter.builder()?.covenant_utxo(
            TOKEN_ACTOR,
            token_state,
            2 * KAS,
            lab::BIRTH - 1,
            false,
            Some(TOKEN.parse()?),
        )?,
    };
    let manifest_value = oracle_node::fifty_manifest::make_manifest(
        &serde_json::json!({"name":"Native fifty fixture","query_at":1800000000,"sources":[{"url":"https://api.example.com/value","select":{"kind":"pointer","path":"/value"},"as":"json","stamp":null}]}),
        &hex::encode(public(&key(7))),
        &"22".repeat(32),
    )?;
    let manifest = oracle_node::protocol::canonical(&manifest_value)?;
    let consumer = if contract {
        use sha2::{Digest, Sha256};
        let st = state! {owner:public(&key(7)),nonce:vec![33;32],expectedNetwork:network.to_vec(),manifestHash:Sha256::digest(&manifest).to_vec(),boundJobId:vec![0;32],minimumAnswers:25i64,decimalValue:vec![0;41],count:0i64,phase:0i64,stage:0i64};
        let f = funding(80, 20 * KAS);
        let ctx = argent_runtime::TxContext::new()
            .input(f.outpoint, f.utxo.clone(), vec![], 0)
            .actor_genesis_output(0, "launch::caller", CALLER, st.clone(), KAS)
            .output(f.change_script, None, 19 * KAS - lab::FEE);
        let mut tx = adapter.builder()?.build_unsigned(&ctx)?;
        tx.inputs[0].signature_script = kaspa_txscript::script_builder::ScriptBuilder::new()
            .add_data(&signature(&tx, std::slice::from_ref(&f.utxo), 0, &key(7)))?
            .drain();
        fixture::execute_at_daa(&mut tx, &[f.utxo], lab::BIRTH + 5)?;
        Some(ChainCell::from_tx(&tx, 0, lab::BIRTH + 5, CALLER, st)?)
    } else {
        None
    };
    let caller_id = consumer
        .as_ref()
        .map(|c| c.id().unwrap().as_bytes())
        .unwrap_or([0; 32]);
    let g = GenesisRequest {
        network,
        manifest: manifest.clone(),
        query_at: 1_800_000_000_000,
        wallet_owner: public(&key(7)).try_into().unwrap(),
        caller_id,
        source_count: 1,
        token,
        funding: funding(2, 400 * KAS),
    };
    let (mut tx, e, s) = signed(adapter.prepare_genesis(&g)?, None)?;
    fixture::execute_at_daa(&mut tx, &e, lab::BIRTH + 10).context("genesis VM")?;
    let discovered = adapter.discover_jobs(&manifest_value, &tx, lab::BIRTH + 10)?;
    {
        assert_eq!(discovered.len(), 1);
        adapter.discover_job_companions(&discovered[0].0, &tx, lab::BIRTH + 10)?;
    }
    let mut cells = outputs(&tx, s, lab::BIRTH + 10)?;
    let job = cells.remove(0);
    let pledge = cells.remove(0);
    let token = cells.remove(0);
    let origin = g.funding.outpoint;
    let original_consumer = consumer.clone();
    let a = ActivationRequest {
        job,
        pledge,
        token,
        job_origin: origin,
        consumer: if answer_count == 0 { None } else { consumer },
        manifest,
        funding: funding(3, 20 * KAS),
    };
    let (mut tx, e, s) = signed(adapter.prepare_activation(&a)?, None)?;
    fixture::execute_at_daa(&mut tx, &e, lab::BIRTH + 11).context("activation VM")?;
    assert!(
        adapter
            .derive_job_successor(&a.job, &tx, lab::BIRTH + 11)?
            .is_some()
    );
    let mut cells = outputs(&tx, s, lab::BIRTH + 11)?;
    let job = cells.remove(0);
    let pledge = cells.remove(0);
    let token = cells.remove(0);
    let consumer = cells.pop().or(original_consumer);
    adapter.validate_job(&job)?;
    if answer_count == 0 {
        let f = FinalizeRequest {
            job,
            pledge,
            token,
            job_origin: origin,
            consumer,
            funding: funding(6, 20 * KAS),
        };
        let (mut tx, e, s) = signed(adapter.prepare_finalize(&f)?, None)?;
        fixture::execute_at_daa(&mut tx, &e, lab::BIRTH + 20)?;
        assert_eq!(tx.outputs[1].value, (101 + u64::from(contract)) * KAS);
        let next = outputs(&tx, s, lab::BIRTH + 20)?;
        assert_eq!(
            adapter
                .validate_job(next.iter().find(|c| c.actor == JOB).unwrap())?
                .phase,
            3
        );
        reclaim_anchor(&adapter, &next, origin, lab::BIRTH + 21, contract)?;
        return Ok(());
    }
    let rr = ReceiptRequest {
        job: job.clone(),
        job_origin: origin,
        stake: cell(STAKE, stake.state.clone(), &stake.gate),
        token: cell(TOKEN_ACTOR, stake.tokens.clone(), &stake.token),
        stake_origin: stake.author,
        value: parse_decimal("-123.45678900000000000001")?,
        funding: funding(4, 20 * KAS),
    };
    let (mut tx, e, s) = signed(adapter.prepare_receipt(&rr)?, Some(&lab::node_key(1)))?;
    fixture::execute_at_daa(&mut tx, &e, lab::BIRTH + 12).context("receipt VM")?;
    let mut cells = outputs(&tx, s, lab::BIRTH + 12)?;
    let sg = cells.remove(0);
    let st = cells.remove(0);
    let rc = cells.remove(0);
    let r = AdmissionRequest {
        job,
        stake: sg,
        token: st,
        receipt: rc,
        job_origin: origin,
        stake_origin: stake.author,
        value: rr.value,
        funding: funding(5, 20 * KAS),
        current_daa: lab::BIRTH + WAIT + 2,
    };
    assert!(
        adapter
            .prepare_admission(&AdmissionRequest {
                current_daa: lab::BIRTH + WAIT,
                ..r.clone()
            })
            .is_err()
    );
    let mut bad = r.clone();
    bad.value = parse_decimal("5")?;
    assert!(adapter.prepare_admission(&bad).is_err());
    // Re-sign all real inputs after removing the answer payload. The reward
    // output remains present, so rejection must come from actual covenant/VM
    // validation rather than simply from stale signatures. This proves answer
    // binding, not that any external API was honestly queried.
    let mut no_answer = adapter.prepare_admission(&r)?;
    assert_eq!(no_answer.transaction.outputs[4].value, REWARD);
    no_answer.transaction.payload.clear();
    assert!(
        signed(no_answer, Some(&lab::node_key(1))).is_err(),
        "an absent answer must not authorize the 2-KAS reward"
    );
    let (mut tx, e, s) = if std::env::var_os("ORACLE_STAKE_FEE_PROFILE").is_some() {
        native_profile_admission(&r, 1)?
    } else {
        signed(adapter.prepare_admission(&r)?, Some(&lab::node_key(1)))?
    };
    assert!(
        governance_consensus_adapter::validate(&tx, &e, lab::BIRTH + WAIT, 2_000_000_000_001)
            .is_err()
    );
    fixture::execute_at_daa(&mut tx, &e, r.current_daa).context("admission VM")?;
    assert!(
        adapter
            .derive_job_successor(&r.job, &tx, r.current_daa)?
            .is_some()
    );
    assert_eq!(tx.outputs[4].value, REWARD);
    assert_eq!(
        tx.outputs[4].script_public_key,
        p2pk(&public(&lab::node_key(1)))
    );
    let mut attack = tx.clone();
    attack.outputs[4].value -= 1;
    attack.outputs[5].value += 1;
    assert!(fixture::execute_at_daa(&mut attack, &e, r.current_daa).is_err());
    let mut cells = outputs(&tx, s, r.current_daa)?;
    let sg = cells.remove(0);
    let st = cells.remove(0);
    let mut job = cells.remove(0);
    let rc = cells.remove(0);
    assert_eq!(adapter.validate_job(&job)?.median, rr.value);
    assert!(
        adapter
            .prepare_admission(&AdmissionRequest {
                job: job.clone(),
                stake: sg,
                token: st,
                receipt: rc,
                ..r.clone()
            })
            .is_err()
    );
    let mut bad = adapter.prepare_admission(&r)?;
    bad.transaction.outputs[4].value -= 1;
    bad.transaction.outputs[5].value += 1;
    let error = signed(bad, Some(&lab::node_key(1))).unwrap_err();
    assert!(error.to_string().contains("input"), "{error:#}");
    for (i, stake) in stakes.into_iter().enumerate() {
        let value = parse_decimal(&format!("{}e{}", i as i64 - 20, i as i64 - 25))?;
        let rr = ReceiptRequest {
            job: job.clone(),
            job_origin: origin,
            stake: cell(STAKE, stake.state.clone(), &stake.gate),
            token: cell(TOKEN_ACTOR, stake.tokens.clone(), &stake.token),
            stake_origin: stake.author,
            value,
            funding: funding(90 + i as u8, 20 * KAS),
        };
        let (mut tx, e, s) = signed(
            adapter.prepare_receipt(&rr)?,
            Some(&lab::node_key(stake.node)),
        )?;
        fixture::execute_at_daa(&mut tx, &e, lab::BIRTH + WAIT + 3 + i as u64)?;
        let mut c = outputs(&tx, s, lab::BIRTH + WAIT + 3 + i as u64)?;
        let ar = AdmissionRequest {
            job: job.clone(),
            stake: c.remove(0),
            token: c.remove(0),
            receipt: c.remove(0),
            job_origin: origin,
            stake_origin: stake.author,
            value,
            funding: funding(145 + i as u8, 20 * KAS),
            current_daa: lab::BIRTH + WAIT + 4 + i as u64,
        };
        let (mut tx, e, s) = if std::env::var_os("ORACLE_STAKE_FEE_PROFILE").is_some()
            && [25, 50].contains(&stake.node)
        {
            native_profile_admission(&ar, stake.node)?
        } else {
            signed(
                adapter.prepare_admission(&ar)?,
                Some(&lab::node_key(stake.node)),
            )?
        };
        fixture::execute_at_daa(&mut tx, &e, ar.current_daa)?;
        assert_eq!(tx.outputs[4].value, REWARD);
        let next = outputs(&tx, s, ar.current_daa)?;
        job = next[2].clone();
        assert_eq!(adapter.validate_job(&job)?.count, i + 2);
        if (i + 2) % 10 == 0 {
            eprintln!("native fifty admissions: {}", i + 2);
        }
    }
    assert_eq!(adapter.validate_job(&job)?.count, answer_count as usize);
    if answer_count == 50 {
        assert_eq!(adapter.validate_job(&job)?.phase, 2);
    }
    let final_now = job.utxo.block_daa_score + 1;
    let f = FinalizeRequest {
        job,
        pledge,
        token,
        job_origin: origin,
        consumer,
        funding: funding(6, 20 * KAS),
    };
    let (mut tx, e, s) = signed(adapter.prepare_finalize(&f)?, None)?;
    fixture::execute_at_daa(&mut tx, &e, final_now)?;
    assert!(
        adapter
            .derive_job_successor(&f.job, &tx, final_now)?
            .is_some()
    );
    assert_eq!(tx.lock_time, 0);
    assert_eq!(
        tx.outputs[1].value,
        (101 - 2 * answer_count as u64 + u64::from(contract)) * KAS
    );
    let next = outputs(&tx, s, final_now)?;
    assert_eq!(
        adapter
            .validate_job(next.iter().find(|c| c.actor == JOB).unwrap())?
            .phase,
        4
    );
    reclaim_anchor(&adapter, &next, origin, final_now + 1, contract)?;
    Ok(())
}

fn reclaim_anchor(
    adapter: &FiftyAdapter,
    next: &[ChainCell],
    origin: Origin,
    daa: u64,
    contract: bool,
) -> Result<()> {
    let job = next
        .iter()
        .find(|c| c.actor == JOB)
        .context("closed result")?
        .clone();
    let consumer = next.iter().find(|c| c.actor == CALLER).cloned();
    assert_eq!(consumer.is_some(), contract);
    let r = oracle_node::fifty_v2::AnchorReclaimRequest {
        job: job.clone(),
        job_origin: origin,
        consumer,
        funding: funding(250, 20 * KAS),
    };
    assert!(
        signed(
            oracle_node::fifty_v2::prepare_anchor_reclaim(adapter, &r)?,
            Some(&key(8))
        )
        .is_err()
    );
    let (mut tx, e, s) = signed(
        oracle_node::fifty_v2::prepare_anchor_reclaim(adapter, &r)?,
        None,
    )?;
    governance_consensus_adapter::validate(&tx, &e, daa, 2_000_000_000_001)?;
    fixture::execute_at_daa(&mut tx, &e, daa)?;
    assert!(tx.outputs.iter().all(|o| {
        o.covenant
            .is_none_or(|c| c.covenant_id != job.id().unwrap())
    }));
    assert_eq!(
        tx.outputs[0].value,
        r.consumer.as_ref().map_or(KAS, |c| c.utxo.amount + KAS)
    );
    assert!(s.iter().all(|(_, a, _)| a != JOB));
    let mut bad = tx.clone();
    bad.outputs[0].value -= 1;
    bad.outputs[1].value += 1;
    assert!(fixture::execute_at_daa(&mut bad, &e, daa).is_err());
    let mut fake = r.clone();
    fake.job_origin.index = fake.job_origin.index.wrapping_add(1);
    assert!(oracle_node::fifty_v2::prepare_anchor_reclaim(adapter, &fake).is_err());
    Ok(())
}

// Opt-in real native-wallet fee profiling uses only deterministic public fixture
// keys, temporary protected files and synthetic UTXOs. No RPC or broadcast.
fn native_profile_admission(request: &AdmissionRequest, node: u16) -> Result<SignedFixture> {
    use std::os::unix::fs::PermissionsExt;
    let key = lab::node_key(node);
    let owner = p2pk(&public(&key));
    let mut r = request.clone();
    r.funding.utxo.script_public_key = owner.clone();
    r.funding.change_script = owner.clone();
    r.funding.fee = 10_000;
    let extras = (0..2)
        .map(|i| FundingInput {
            outpoint: lab::tagged_point(node, 210 + i, 0),
            utxo: UtxoEntry::new(10 * KAS, owner.clone(), lab::BIRTH - 1, false, None),
            change_script: owner.clone(),
            fee: 0,
        })
        .collect::<Vec<_>>();
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("synthetic-wallet.json");
    std::fs::write(
        &path,
        serde_json::to_vec(
            &serde_json::json!({"network":"kaspa-mainnet","private_key":hex::encode(key.secret_key().secret_bytes())}),
        )?,
    )?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    let result=oracle_node::wallet::Wallet::new(&path).call("fifty-admit",serde_json::json!({"node_key":hex::encode(public(&key)),"admission":r,"fifty_extra_funding":extras,"fee_rate_milli":"1000","minimum_relay_fee_rate_milli":"100000","max_fee_sompi":"50000000"}))?;
    oracle_node::wallet::operator::validate_prepared(&result)?;
    let tx: Transaction =
        oracle_node::chain::rpc::to_native_transaction(&result["transaction"])?.try_into()?;
    let entries = result["input_utxos"]
        .as_array()
        .context("native public input proofs")?
        .iter()
        .map(|proof| {
            let u = &proof["utxoEntry"];
            Ok(UtxoEntry::new(
                u["amount"].as_str().context("amount")?.parse()?,
                kaspa_consensus_core::tx::ScriptPublicKey::new(
                    u["scriptPublicKey"]["version"].as_u64().unwrap() as u16,
                    hex::decode(u["scriptPublicKey"]["scriptPublicKey"].as_str().unwrap())?.into(),
                ),
                u["blockDaaScore"].as_str().unwrap().parse()?,
                false,
                u["covenantId"].as_str().map(str::parse).transpose()?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let next = serde_json::from_value(result["next_states"].clone())?;
    let mut measured = tx.clone();
    argent_runtime::execute_transaction_with_covenants(&mut measured, entries.clone())?;
    let fee = oracle_node::wallet::prepared_fee_requirements(&result, 100_000)?;
    eprintln!(
        "V5_NATIVE_FEE node={} funding=3 fee={} relay_mass={} mass={} frozen={:?} measured={:?}",
        node,
        result["fee_sompi"],
        fee["relay_mass"],
        fee["mass"],
        tx.inputs
            .iter()
            .map(|i| i.compute_commit.compute_budget().unwrap_or_default())
            .collect::<Vec<_>>(),
        measured
            .inputs
            .iter()
            .map(|i| i.compute_commit.compute_budget().unwrap_or_default())
            .collect::<Vec<_>>()
    );
    assert!(result["fee_sompi"].as_str().unwrap().parse::<u64>()? <= 50_000_000);
    Ok((tx, entries, next))
}
