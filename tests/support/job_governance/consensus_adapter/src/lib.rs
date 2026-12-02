//! Original pinned Kaspa transaction validators for offline synthetic fixtures.
//! This adapter does not provide a DAG, UTXO set, mempool or live-chain proof.
//! The five upstream validator source files are unmodified (see SHA manifest).
//! Caller supplies authenticated UTXOs and header context in production; here
//! those inputs are explicitly synthetic fixtures.
pub mod constants {
    pub use kaspa_consensus_core::config::constants::*;
    pub use kaspa_consensus_core::constants::*;
}
// Preserve the pinned upstream constructor rather than changing reviewed code.
#[allow(clippy::too_many_arguments)]
#[rustfmt::skip]
pub mod processes {
    pub mod transaction_validator;
}
use kaspa_consensus_core::{
    config::params::MAINNET_PARAMS,
    errors::tx::TxResult,
    mass::MassCalculator,
    tx::{PopulatedTransaction, Transaction, UtxoEntry},
};
use processes::transaction_validator::{
    TransactionValidator, tx_validation_in_utxo_context::TxValidationFlags,
};

/// Mainnet parameters at the pinned revision, unmodified. Includes original
/// isolation, header/finality, native conservation, mass commitment, CSV age,
/// covenant-info and all input script checks. The fixture's current DAA must
/// actually be after Toccata activation to evaluate these covenant contracts.
pub fn validate(
    tx: &Transaction,
    entries: &[UtxoEntry],
    daa: u64,
    median_time_ms: u64,
) -> TxResult<u64> {
    let params = &MAINNET_PARAMS;
    let validator = TransactionValidator::new(
        params.max_tx_inputs,
        params.max_tx_outputs,
        params.max_signature_script_len(),
        params.max_script_public_key_len,
        params.coinbase_payload_script_public_key_max_len,
        params.coinbase_maturity(),
        params.ghostdag_k(),
        Default::default(),
        MassCalculator::new_with_consensus_params(params),
        params.toccata_activation,
        params.mass_per_sig_op,
    );
    validator.validate_tx_in_isolation(tx)?;
    validator.validate_tx_in_header_context_with_args(tx, daa, median_time_ms)?;
    validator.validate_populated_transaction_and_get_fee(
        &PopulatedTransaction::new(tx, entries.to_vec()),
        daa,
        daa,
        TxValidationFlags::Full,
        None,
        None,
    )
}
