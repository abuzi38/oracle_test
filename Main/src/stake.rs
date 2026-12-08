//! Live public StakeV5 pair and ordinary KAS funding selection.
use anyhow::{Context, Result, ensure};
use argent_runtime::ArtifactValue;
use kaspa_consensus_core::tx::{ScriptPublicKey, TransactionOutpoint, UtxoEntry};
use oracle_node::{
    chain::{contracts, rpc::Rpc},
    fifty::{ChainCell, FundingInput},
    governance, stake_v5,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const MAX_RPC_UTXOS: usize = 10_000;

pub struct StakeCells {
    pub gate: ChainCell,
    pub token: ChainCell,
    pub stake_origin: TransactionOutpoint,
    pub amount_atoms: u64,
    pub birth_daa: u64,
}

pub struct FundingSelection {
    pub primary: FundingInput,
    pub extra: Vec<FundingInput>,
}

/// Find the exact live receipt output derived from the frozen answer.
pub fn discover_receipt(
    rpc: &dyn Rpc,
    job: &ChainCell,
    stake: &StakeCells,
    node_key: &str,
    value: &[u8; 41],
) -> Result<Option<ChainCell>> {
    let node: [u8; 32] = hex::decode(node_key)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("node key width"))?;
    ensure!(
        stake.gate.state.get("nodeKey") == Some(&ArtifactValue::Bytes(node.to_vec())),
        "receipt stake owner differs"
    );
    let job_id = job.id()?;
    let payload = oracle_node::fifty::answer_payload(
        &governance::network_id("kaspa-mainnet"),
        &job_id.as_bytes(),
        &node,
        value,
    );
    let mut state = stake.gate.state.clone();
    state.insert(
        "birthDaa".into(),
        ArtifactValue::Bytes(stake.birth_daa.to_le_bytes().to_vec()),
    );
    state.insert("receipt".into(), ArtifactValue::Bool(true));
    state.insert(
        "jobId".into(),
        ArtifactValue::Bytes(job_id.as_bytes().to_vec()),
    );
    state.insert("round".into(), ArtifactValue::Bytes(vec![0; 8]));
    state.insert(
        "answerHash".into(),
        ArtifactValue::Bytes(Sha256::digest(payload).to_vec()),
    );
    let script = stake_v5::artifacts()?
        .builder()?
        .genesis_output(
            stake_v5::STAKE_ACTOR,
            state.clone(),
            stake_v5::RECEIPT_CARRIER,
        )?
        .script_public_key;
    let response = rpc.call(
        "getUtxosByAddresses",
        &json!({"addresses":[contracts::address(script.script())?]}),
    )?;
    let rows = response["entries"]
        .as_array()
        .context("receipt UTXO entries missing")?;
    ensure!(
        rows.len() <= MAX_RPC_UTXOS,
        "receipt UTXO response exceeds bound"
    );
    let expected_script = json!({"version":0,"scriptPublicKey":hex::encode(script.script())});
    let covenant_id = stake.gate.id()?.to_string();
    let mut matched = Vec::new();
    for row in rows {
        if row["utxoEntry"]["scriptPublicKey"] != expected_script {
            continue;
        }
        ensure!(
            row["utxoEntry"]["covenantId"] == covenant_id,
            "receipt covenant identity differs"
        );
        let (point, entry) = parse_entry(row)?;
        ensure!(
            entry.amount == stake_v5::RECEIPT_CARRIER && entry.block_daa_score > 0,
            "receipt carrier or acceptance differs"
        );
        matched.push(ChainCell {
            actor: stake_v5::STAKE_ACTOR.into(),
            state: state.clone(),
            outpoint: point,
            utxo: entry,
        });
    }
    ensure!(matched.len() <= 1, "ambiguous matching live receipts");
    Ok(matched.pop())
}

/// Parse pinned preview input proofs into cells for live-chain validation.
pub fn prepared_inputs(preview: &Value) -> Result<Vec<ChainCell>> {
    let rows = preview["input_utxos"]
        .as_array()
        .context("prepared input proofs missing")?;
    ensure!(
        !rows.is_empty() && rows.len() <= 69,
        "prepared input proof count invalid"
    );
    let mut seen = BTreeSet::new();
    rows.iter()
        .map(|row| {
            let (outpoint, utxo) = parse_entry(row)?;
            ensure!(
                seen.insert(outpoint.to_string()),
                "duplicate prepared input"
            );
            Ok(ChainCell {
                actor: String::new(),
                state: Default::default(),
                outpoint,
                utxo,
            })
        })
        .collect()
}

/// Reconstruct both pinned scripts and the canonical stake ID from a public descriptor,
/// then require one matching live gate/token pair from the Kaspa node.
pub fn discover_stake(
    rpc: &dyn Rpc,
    descriptor: &Value,
    node_key: &str,
    job_birth_daa: u64,
    current_daa: u64,
) -> Result<StakeCells> {
    let state = stake_v5::builder::stake_from_descriptor(descriptor)?;
    ensure!(
        hex::encode(state.node) == node_key.to_ascii_lowercase(),
        "stake owner differs"
    );
    ensure!(
        state.network == governance::network_id("kaspa-mainnet"),
        "stake network differs"
    );
    ensure!(
        state.amount_atoms >= stake_v5::TIER_ATOMS,
        "stake has no full tier"
    );
    let artifacts = stake_v5::artifacts()?;
    let builder = artifacts.builder()?;
    let stake_id = hex::encode(stake_v5::builder::canonical_stake_id(&builder, &state)?);
    let mut initial = state.clone();
    initial.birth_daa = 0;
    let mut candidates = vec![initial];
    let original_birth = if state.birth_daa > 0 {
        Some(state.birth_daa)
    } else {
        descriptor["original_birth_daa"]
            .as_str()
            .or_else(|| descriptor["gate"]["utxoEntry"]["blockDaaScore"].as_str())
            .map(|raw| raw.parse::<u64>())
            .transpose()?
            .filter(|daa| *daa > 0)
    };
    if let Some(birth) = original_birth {
        let mut initialized = state.clone();
        initialized.birth_daa = birth;
        candidates.push(initialized);
    }
    let mut matched = Vec::new();
    for candidate in candidates {
        let gate_script = builder
            .genesis_output(
                stake_v5::STAKE_ACTOR,
                candidate.to_state()?,
                stake_v5::CARRIER,
            )?
            .script_public_key;
        let token_state = stake_v5::builder::locked_token_state(&builder, &candidate)?;
        let token_script = builder
            .genesis_output(stake_v5::TOKEN_ACTOR, token_state.clone(), 1)?
            .script_public_key;
        let response = rpc.call(
            "getUtxosByAddresses",
            &json!({"addresses": [
                contracts::address(gate_script.script())?, contracts::address(token_script.script())?
            ]}),
        )?;
        let rows = response["entries"]
            .as_array()
            .context("stake UTXO entries missing")?;
        ensure!(
            rows.len() <= MAX_RPC_UTXOS,
            "stake UTXO response exceeds bound"
        );
        let gate_hex = hex::encode(gate_script.script());
        let token_hex = hex::encode(token_script.script());
        for gate in rows {
            if gate["outpoint"]["index"] != 0
                || gate["utxoEntry"]["covenantId"] != stake_id
                || gate["utxoEntry"]["scriptPublicKey"]
                    != json!({"version":0,"scriptPublicKey":gate_hex})
                || gate["utxoEntry"]["isCoinbase"] != false
            {
                continue;
            }
            let (gate_point, gate_utxo) = parse_entry(gate)?;
            ensure!(
                gate_utxo.amount == stake_v5::CARRIER && gate_utxo.block_daa_score > 0,
                "stake gate carrier or accepted birth differs"
            );
            let pair: Vec<&Value> = rows
                .iter()
                .filter(|token| {
                    token["outpoint"]["index"] == 1
                        && token["outpoint"]["transactionId"] == gate["outpoint"]["transactionId"]
                        && token["utxoEntry"]["covenantId"] == contracts::TOKEN_ID
                        && token["utxoEntry"]["scriptPublicKey"]
                            == json!({"version":0,"scriptPublicKey":token_hex})
                        && token["utxoEntry"]["isCoinbase"] == false
                })
                .collect();
            ensure!(
                pair.len() == 1,
                "canonical stake token pair missing or ambiguous"
            );
            let (token_point, token_utxo) = parse_entry(pair[0])?;
            ensure!(
                token_utxo.amount > 0 && token_utxo.block_daa_score == gate_utxo.block_daa_score,
                "stake token creation differs"
            );
            ensure!(
                candidate.birth_daa == 0 || candidate.birth_daa <= gate_utxo.block_daa_score,
                "stake birth exceeds live output birth"
            );
            let birth = if candidate.birth_daa == 0 {
                gate_utxo.block_daa_score
            } else {
                candidate.birth_daa
            };
            ensure!(birth < job_birth_daa, "stake was not born before job");
            ensure!(
                current_daa
                    >= birth
                        .checked_add(stake_v5::MATURITY_DAA + 1)
                        .context("stake maturity overflow")?,
                "stake is not mature"
            );
            matched.push(StakeCells {
                gate: ChainCell {
                    actor: stake_v5::STAKE_ACTOR.into(),
                    state: candidate.to_state()?,
                    outpoint: gate_point,
                    utxo: gate_utxo,
                },
                token: ChainCell {
                    actor: stake_v5::TOKEN_ACTOR.into(),
                    state: token_state.clone(),
                    outpoint: token_point,
                    utxo: token_utxo,
                },
                stake_origin: state.origin_author.native()?,
                amount_atoms: state.amount_atoms,
                birth_daa: birth,
            });
        }
    }
    ensure!(
        matched.len() == 1,
        "exactly one canonical live stake required"
    );
    Ok(matched.remove(0))
}

/// Selects confirmed ordinary P2PK inputs only; exclusive reservations come from Main's journal.
pub fn select_funding(
    rpc: &dyn Rpc,
    node_key: &str,
    carrier_sompi: u64,
    fee_sompi: u64,
    fee_ceiling_sompi: u64,
    max_inputs: usize,
    reserved: &BTreeSet<String>,
) -> Result<FundingSelection> {
    ensure!((1..=64).contains(&max_inputs), "invalid funding input cap");
    ensure!(fee_sompi > 0, "zero transaction fee");
    ensure!(
        fee_ceiling_sompi >= fee_sompi,
        "fee ceiling below initial fee"
    );
    let key = hex::decode(node_key)?;
    ensure!(key.len() == 32, "node key width");
    let mut script = Vec::with_capacity(34);
    script.push(0x20);
    script.extend(key);
    script.push(0xac);
    let address = contracts::address(&script)?;
    let response = rpc.call("getUtxosByAddresses", &json!({"addresses":[address]}))?;
    let rows = response["entries"]
        .as_array()
        .context("wallet UTXO entries missing")?;
    ensure!(
        rows.len() <= MAX_RPC_UTXOS,
        "wallet UTXO response exceeds bound"
    );
    let expected_script = json!({"version":0,"scriptPublicKey":hex::encode(&script)});
    let mut candidates = Vec::new();
    for row in rows {
        if !row["utxoEntry"]["covenantId"].is_null()
            || row["utxoEntry"]["isCoinbase"] != false
            || row["utxoEntry"]["scriptPublicKey"] != expected_script
        {
            continue;
        }
        let (point, entry) = parse_entry(row)?;
        if entry.amount == 0
            || entry.block_daa_score == 0
            || reserved.contains(&format!("{}:{}", point.transaction_id, point.index))
        {
            continue;
        }
        candidates.push((point, entry));
    }
    candidates.sort_by(|a, b| {
        b.1.amount
            .cmp(&a.1.amount)
            .then_with(|| a.0.to_string().cmp(&b.0.to_string()))
    });
    let target = carrier_sompi
        .checked_add(fee_ceiling_sompi)
        .context("funding target overflow")?;
    let mut selected = Vec::new();
    let mut total = 0u64;
    for (point, entry) in candidates.into_iter().take(max_inputs) {
        total = total
            .checked_add(entry.amount)
            .context("funding amount overflow")?;
        selected.push(FundingInput {
            outpoint: point,
            change_script: entry.script_public_key.clone(),
            utxo: entry,
            fee: 0,
        });
        if total > target {
            break;
        }
    }
    ensure!(
        total > target && !selected.is_empty(),
        "insufficient unreserved KAS funding"
    );
    let mut primary = selected.remove(0);
    primary.fee = fee_sompi;
    Ok(FundingSelection {
        primary,
        extra: selected,
    })
}

fn parse_entry(row: &Value) -> Result<(TransactionOutpoint, UtxoEntry)> {
    let outpoint = &row["outpoint"];
    let utxo = &row["utxoEntry"];
    let txid = outpoint["transactionId"]
        .as_str()
        .context("outpoint txid missing")?;
    let index = outpoint["index"]
        .as_u64()
        .context("outpoint index missing")?;
    ensure!(index <= u32::MAX as u64, "outpoint index overflow");
    let amount = canonical_u64(&utxo["amount"])?;
    let daa = canonical_u64(&utxo["blockDaaScore"])?;
    ensure!(utxo["isCoinbase"] == false, "coinbase input forbidden");
    ensure!(
        utxo["scriptPublicKey"]["version"] == 0,
        "script version differs"
    );
    let script = hex::decode(
        utxo["scriptPublicKey"]["scriptPublicKey"]
            .as_str()
            .context("script missing")?,
    )?;
    let covenant = if utxo["covenantId"].is_null() {
        None
    } else {
        Some(
            utxo["covenantId"]
                .as_str()
                .context("covenant ID missing")?
                .parse()?,
        )
    };
    Ok((
        TransactionOutpoint::new(txid.parse()?, index as u32),
        UtxoEntry::new(
            amount,
            ScriptPublicKey::new(0, script.into()),
            daa,
            false,
            covenant,
        ),
    ))
}

fn canonical_u64(value: &Value) -> Result<u64> {
    let raw = value
        .as_str()
        .context("canonical decimal string required")?;
    let parsed = raw.parse::<u64>()?;
    ensure!(parsed.to_string() == raw, "noncanonical decimal integer");
    Ok(parsed)
}
