//! Shared real native signing for deterministic public fixture keys only.
use super::fixture::{key, signature};
use anyhow::Result;
use kaspa_consensus_core::tx::{Transaction, UtxoEntry};
use oracle_node::fifty::{PreparedTransaction, STAKE, State};
pub(super) type SignedFixture = (Transaction, Vec<UtxoEntry>, Vec<(u32, String, State)>);

pub(super) fn signed(
    mut p: PreparedTransaction,
    node: Option<&secp256k1::Keypair>,
) -> Result<SignedFixture> {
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
