//! Public discovery hints survive disposable delivery rows. They never prove liveness.
use super::*;
impl Store {
    pub fn v5_stake_descriptors(&self) -> Result<Vec<Value>> {
        self.meta("v5_stake_lineages")?
            .map(|raw| Ok(serde_json::from_str(&raw)?))
            .unwrap_or_else(|| Ok(Vec::new()))
    }
    pub(super) fn retain_v5_stake_descriptor(&self, stake: &Value) -> Result<()> {
        let mut known = self.v5_stake_descriptors()?;
        let id = &stake["gate"]["utxoEntry"]["covenantId"];
        ensure!(id.is_string(), "V5 stake hint covenant identity missing");
        if let Some(old) = known.iter_mut().find(|r| {
            r["gate"]["utxoEntry"]["covenantId"] == *id
                && r["amount_raw"] == stake["amount_raw"]
                && r["birth_daa"] == stake["birth_daa"]
        }) {
            *old = stake.clone();
        } else {
            known.push(stake.clone());
        }
        ensure!(
            known.len() <= self.limits["max_wallet_cells"] as usize,
            "V5 stake lineage capacity reached; increase storage.max_wallet_cells; retained hints remain unchanged"
        );
        self.set_meta("v5_stake_lineages", &canonical(&json!(known))?)
    }
    /// Immutable public transaction payloads, including old DAA-repair variants.
    /// Consumers must authenticate canonical programs and fetch live RPC proofs.
    pub fn fifty_evidence(&self) -> Result<Vec<Value>> {
        let mut evidence = self.discovery_evidence()?;
        for row in self.rows("SELECT payload FROM fifty_variants UNION ALL SELECT payload FROM wallet_transactions UNION ALL SELECT payload FROM reports", [])? {
            let payload: Value = serde_json::from_str(field(&row, "payload")?)?;
            if discovery_payload(&payload) {
                // Current rows can contain refreshed proof metadata for the exact
                // same signed transaction. Keep them ahead of archived hints.
                evidence.insert(field(&payload, "txid")?.to_owned(), payload);
            }
        }
        Ok(evidence.into_values().collect())
    }
    fn discovery_evidence(&self) -> Result<BTreeMap<String, Value>> {
        self.meta("public_discovery_evidence")?
            .map(|raw| Ok(serde_json::from_str(&raw)?))
            .unwrap_or_else(|| Ok(BTreeMap::new()))
    }
    pub(super) fn retain_discovery_evidence(&self, payload: &Value) -> Result<()> {
        if !discovery_payload(payload) {
            return Ok(());
        }
        let id = field(payload, "txid")?;
        let mut known = self.discovery_evidence()?;
        if let Some(old) = known.get(id) {
            ensure!(
                old["transaction"] == payload["transaction"] && old["inputs"] == payload["inputs"],
                "public discovery signed transaction identity changed"
            );
        }
        known.insert(id.to_owned(), payload.clone());
        let raw = canonical(&json!(known))?;
        ensure!(
            raw.len() as i64 <= self.limits["max_discovery_evidence_bytes"],
            "public discovery evidence byte capacity reached; increase storage.max_discovery_evidence_bytes; financial evidence retained"
        );
        self.set_meta("public_discovery_evidence", &raw)
    }
}
fn discovery_payload(payload: &Value) -> bool {
    payload["stake_state"]["protocol"] == 5
        || payload["stake_operation"]
            .as_str()
            .is_some_and(|op| op.starts_with("stake-v5-"))
        || payload["envelope"].is_object()
        || payload
            .as_object()
            .is_some_and(|o| o.keys().any(|key| key.starts_with("fifty_")))
}
