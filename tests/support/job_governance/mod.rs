//! Offline synthetic governance fixtures. No RPC, wallet files, or broadcasting.
use anyhow::{Result, ensure};
use kaspa_consensus_core::{
    config::params::MAINNET_PARAMS,
    hashing::{
        sighash::{SigHashReusedValuesUnsync, calc_schnorr_signature_hash},
        sighash_type::SIG_HASH_ALL,
    },
    mass::{Mass, MassCalculator},
    tx::{PopulatedTransaction, ScriptPublicKey, Transaction, UtxoEntry},
};
use secp256k1::{Keypair, Message, SECP256K1};

pub const KAS: u64 = 100_000_000;

pub fn key(seed: u8) -> Keypair {
    Keypair::from_seckey_slice(SECP256K1, &[seed; 32]).expect("synthetic valid secret")
}

pub fn public(key: &Keypair) -> Vec<u8> {
    key.x_only_public_key().0.serialize().to_vec()
}

pub fn p2pk(public: &[u8]) -> ScriptPublicKey {
    let mut script = vec![32];
    script.extend_from_slice(public);
    script.push(0xac);
    ScriptPublicKey::new(0, script.into())
}

pub fn signature(tx: &Transaction, entries: &[UtxoEntry], index: usize, key: &Keypair) -> Vec<u8> {
    let populated = PopulatedTransaction::new(tx, entries.to_vec());
    let digest = calc_schnorr_signature_hash(
        &populated,
        index,
        SIG_HASH_ALL,
        &SigHashReusedValuesUnsync::new(),
    );
    let signature = SECP256K1.sign_schnorr_no_aux_rand(
        &Message::from_digest_slice(&digest.as_bytes()).unwrap(),
        key,
    );
    let mut bytes = signature.as_ref().to_vec();
    bytes.push(1);
    bytes
}

/// All input scripts plus independent native conservation and mainnet contextual
/// mass. This is not a DAG/UTXO-set/time/maturity consensus validation.
pub fn execute(tx: &mut Transaction, entries: &[UtxoEntry]) -> Result<(u64, u64)> {
    ensure!(tx.inputs.len() == entries.len(), "input proof count");
    let mut points = std::collections::HashSet::new();
    for input in &tx.inputs {
        ensure!(points.insert(input.previous_outpoint), "duplicate input");
    }
    let input_sum = entries
        .iter()
        .try_fold(0u64, |sum, entry| sum.checked_add(entry.amount))
        .ok_or_else(|| anyhow::anyhow!("input sum overflow"))?;
    let output_sum = tx
        .outputs
        .iter()
        .try_fold(0u64, |sum, output| sum.checked_add(output.value))
        .ok_or_else(|| anyhow::anyhow!("output sum overflow"))?;
    let fee = input_sum
        .checked_sub(output_sum)
        .ok_or_else(|| anyhow::anyhow!("native value creation"))?;
    argent_runtime::execute_transaction_with_covenants(tx, entries.to_vec())?;
    let calculator = MassCalculator::new_with_consensus_params(&MAINNET_PARAMS);
    let noncontextual = calculator.calc_non_contextual_masses(tx);
    let contextual = calculator
        .calc_contextual_masses(&PopulatedTransaction::new(tx, entries.to_vec()))
        .ok_or_else(|| anyhow::anyhow!("invalid contextual mass"))?;
    let mass = Mass::new(noncontextual, contextual)
        .normalized_max(&MAINNET_PARAMS.mempool_block_mass_cofactors().after());
    ensure!(
        mass <= MAINNET_PARAMS
            .mempool_block_mass_limits()
            .after()
            .reference(),
        "mainnet normalized mass limit"
    );
    ensure!(fee >= mass, "fee below one sompi per normalized mass unit");
    tx.set_storage_mass(contextual.storage_mass);
    tx.finalize();
    // Independently execute again with finalized compute/storage commitments.
    for index in 0..tx.inputs.len() {
        argent_runtime::execute_input_with_covenants(tx, entries.to_vec(), index)?;
    }
    Ok((fee, mass))
}

/// Script execution and independent native-mass checks followed by the exact
/// pinned isolation/header/populated validators. UTXO and current DAA are fixtures;
/// this deliberately makes no full-consensus or actual-chain maturity claim.
pub fn execute_at_daa(tx: &mut Transaction, entries: &[UtxoEntry], daa: u64) -> Result<(u64, u64)> {
    let result = execute(tx, entries)?;
    governance_consensus_adapter::validate(tx, entries, daa, 2_000_000_000_001)?;
    Ok(result)
}
