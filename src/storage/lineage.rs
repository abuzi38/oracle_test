//! Durable V5 stake lineage and immutable public transaction lookup.
use super::*;
impl Store {
    pub fn prepared_transaction(&self, txid: &str) -> Result<Option<Value>> {
        crate::protocol::hex32(&json!(txid))?;
        let rows=self.rows(concat!(
"SELECT payload FROM reports WHERE txid=?1 UNION ALL SELECT payload FROM wallet_transactions WHERE txid=?1 ",
"UNION ALL SELECT payload FROM reward_attempts WHERE txid=?1"
),[txid])?;
        let mut found = None;
        for row in rows {
            let payload: Value = serde_json::from_str(field(&row, "payload")?)?;
            if let Some(previous) = &found {
                ensure!(
                    *previous == payload,
                    "conflicting immutable transaction payload"
                );
            } else {
                found = Some(payload);
            }
        }
        Ok(found)
    }

    pub(super) fn retain_stake_descriptor(&self, payload: &Value) -> Result<()> {
        self.retain_discovery_evidence(payload)?;
        let stake = &payload["stake_state"];
        if stake["protocol"] == 5 {
            self.retain_v5_stake_descriptor(stake)?;
        }
        Ok(())
    }
}
