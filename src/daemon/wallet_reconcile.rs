//! Operator sends remain one-shot. Confirmation/mempool proofs may update their
//! durable delivery status; unknown disposition never releases reserved inputs.
use super::*;
pub(super) fn reconcile(store: &Store, chain: &Chain) -> Result<()> {
    let fifty: std::collections::BTreeSet<_> = store
        .fifty_transactions()?
        .into_iter()
        .filter_map(|r| r["txid"].as_str().map(str::to_owned))
        .collect();
    for row in store.wallet_transactions(Some(&["submitted"]))? {
        let id = text(&row["txid"])?;
        let payload = &row["payload"];
        if fifty.contains(id) || crate::wallet::operator::legacy_financial_payload(payload) {
            continue;
        }
        let result = (|| -> Result<()> {
            if chain.is_confirmed(payload)? {
                store.mark_wallet_transaction(id, "confirmed")?;
                if store
                    .wallet_delivery(id)?
                    .is_some_and(|d| d["status"] != "replaced")
                {
                    store.record_wallet_delivery(id, "confirmed", None)?;
                }
            } else if chain.is_in_mempool(payload).unwrap_or(false)
                && store
                    .wallet_delivery(id)?
                    .is_some_and(|d| d["status"] != "replaced")
            {
                store.record_wallet_delivery(id, "accepted", None)?;
            }
            Ok(())
        })();
        if result.is_err() {
            crate::logging::event("operator_submission_unresolved");
        }
    }
    Ok(())
}
