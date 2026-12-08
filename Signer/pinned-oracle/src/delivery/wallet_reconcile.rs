//! Operator sends remain one-shot. Confirmation/mempool proofs may update their
//! durable delivery status; unknown disposition never releases reserved inputs.
use crate::{kaspa::Chain, operations::config::text, storage::Store};
use anyhow::Result;
pub(crate) fn reconcile(store: &Store, chain: &Chain) -> Result<()> {
    let cursor = store.meta("operator_reconcile_after")?;
    let rows = store.operator_pending_page(cursor.as_deref(), 1)?;
    let mut after = None;
    for row in rows {
        let id = text(&row["txid"])?;
        after = Some(id.to_owned());
        let payload = &row["payload"];
        if crate::wallet::operator::legacy_financial_payload(payload) {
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
    if let Some(after) = after {
        store.set_meta("operator_reconcile_after", &after)?;
    }
    Ok(())
}
