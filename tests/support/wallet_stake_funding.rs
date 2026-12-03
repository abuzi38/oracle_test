//! Local consensus-proven stake funding; all keys, funds and RPCs are synthetic.
use super::*;

struct OfflineIndex(std::sync::atomic::AtomicUsize);
impl Reader for OfflineIndex {
    fn read(&self, _: Source, _: &str, _: &Value) -> Result<Snapshot> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        bail!("synthetic indexer outage")
    }
}
#[test]
fn wallet_stake_spends_sufficient_verified_local_tokens_during_indexer_outage() -> Result<()> {
    use std::{
        collections::BTreeSet,
        sync::atomic::{AtomicUsize, Ordering},
    };
    let s = setup(&[3000, 2500, 1500], Outcome::Accept)?;
    s.store.import_wallet_cells(&s.index.tokens)?;
    let reader = OfflineIndex(AtomicUsize::new(0));
    let state = oracle_node::wallet::state::WalletState::new(&s.wallet)?;
    let balance = state.balance_with_reader(&s.chain, &s.store, &BTreeSet::new(), &reader)?;
    assert_eq!(balance["token_balance_available"], false);
    assert_eq!(balance["token_history_complete"], false);
    assert_eq!(
        balance["known_soluni504e_atomic"],
        (7000 * SCALE).to_string()
    );
    assert_eq!(reader.0.load(Ordering::Relaxed), 2);
    let result = stake::deposit_with_reader(
        &s.chain,
        &s.store,
        &s.wallet,
        &s.config,
        7000 * SCALE,
        &reader,
    )?;
    assert_eq!(result["status"], "accepted");
    assert_eq!(
        reader.0.load(Ordering::Relaxed),
        2,
        "sufficient live cells need no additional indexer request"
    );
    assert_eq!(s.rpc.sends.lock().unwrap().len(), 1);
    validate_prepared(&s.store.wallet_transactions(None)?[0]["payload"])?;
    Ok(())
}
#[test]
fn wallet_stake_local_fallback_rejects_spent_reserved_or_substituted_tokens() -> Result<()> {
    use std::sync::atomic::AtomicUsize;
    for invalid in ["spent", "reserved", "covenant", "script", "amount"] {
        let s = setup(&[7000], Outcome::Accept)?;
        let mut hints = s.index.tokens.clone();
        if invalid == "amount" {
            hints[0]["amount_raw"] = json!((14000 * SCALE).to_string());
        }
        s.store.import_wallet_cells(&hints)?;
        if invalid == "reserved" {
            s.store.save_wallet_transaction(&json!({"txid":"99".repeat(32),"inputs":[{"txid":hints[0]["outpoint"]["transactionId"],"index":0}]}), "prepared")?;
        } else {
            let mut cells = s.rpc.cells.lock().unwrap();
            match invalid {
                "spent" => {
                    cells.remove(0);
                }
                "covenant" => cells[0]["utxoEntry"]["covenantId"] = json!("ff".repeat(32)),
                "script" => {
                    cells[0]["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"] =
                        json!(format!("20{}ac", "ff".repeat(32)))
                }
                _ => {}
            }
        }
        let before = s.store.wallet_transactions(None)?;
        let reserved = s.store.reserved_inputs()?;
        let reader = OfflineIndex(AtomicUsize::new(0));
        assert!(
            stake::deposit_with_reader(
                &s.chain,
                &s.store,
                &s.wallet,
                &s.config,
                7000 * SCALE,
                &reader
            )
            .is_err(),
            "{invalid}"
        );
        assert!(s.rpc.sends.lock().unwrap().is_empty(), "{invalid}");
        assert_eq!(s.store.wallet_transactions(None)?, before, "{invalid}");
        assert_eq!(s.store.reserved_inputs()?, reserved, "{invalid}");
    }
    Ok(())
}
#[test]
fn wallet_stake_topup_uses_local_change_without_an_indexer() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let s = setup(&[14000], Outcome::Accept)?;
    deposit(&s, 7000)?;
    let node = s.wallet.info()?["node_key"].as_str().unwrap().to_owned();
    let change_script = hex::encode(spk(&token_program(7000 * SCALE, &hex::decode(&node)?, 0)?));
    let mut change = s
        .rpc
        .cells
        .lock()
        .unwrap()
        .iter()
        .find(|r| r["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"] == change_script)
        .unwrap()
        .clone();
    change["asset"] = json!("soluni504e");
    change["amount_raw"] = json!((7000 * SCALE).to_string());
    s.store.import_wallet_cells(&[change])?;
    let reader = OfflineIndex(AtomicUsize::new(0));
    let result = oracle_node::wallet::stake_v5::execute_with_reader(
        &s.chain,
        &s.store,
        &s.wallet,
        &s.config,
        "stake-v5-topup",
        Some(1000 * SCALE),
        &reader,
    )?;
    assert_eq!(result["status"], "accepted");
    assert_eq!(reader.0.load(Ordering::Relaxed), 0);
    assert_eq!(s.rpc.sends.lock().unwrap().len(), 2);
    let live = oracle_node::wallet::stake_v5::live_stakes(&s.chain, &s.store, &s.config, &node)?;
    assert_eq!(live[0]["amount_raw"], (8000 * SCALE).to_string());
    assert_eq!(
        live[0]["birth_daa"], "0",
        "topup resets full-stake maturity"
    );
    Ok(())
}
