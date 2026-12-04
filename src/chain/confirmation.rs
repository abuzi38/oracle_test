//! Confirmation rules of the pinned node profile.
use super::*;
impl Chain {
    pub fn submit(&self, prepared: &Value) -> Result<String> {
        ensure!(
            !crate::wallet::operator::legacy_financial_payload(prepared),
            "unsupported legacy transaction; journals and reservations retained"
        );
        let expected = hex32(&prepared["txid"])?;
        ensure!(
            prepared["transaction"].is_object(),
            "frozen transaction required"
        );
        let v = self.rpc.call(
            "submitTransaction",
            &json!({"transaction":prepared["transaction"],"allowOrphan":false}),
        )?;
        ensure!(v["transactionId"] == expected, "submitted identity differs");
        Ok(expected.into())
    }
    /// A matching mempool entry proves propagation, never chain acceptance.
    /// Absence or RPC failure must not release inputs or replace signed bytes.
    pub fn is_in_mempool(&self, prepared: &Value) -> Result<bool> {
        let expected = hex32(&prepared["txid"])?;
        let request = json!({"transactionId":expected});
        let response = match self.rpc.call("getMempoolEntry", &request) {
            Ok(response) => response,
            Err(error) if rpc::expected_mempool_miss("getMempoolEntry", &request, &error) => {
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        let transaction = &response["mempoolEntry"]["transaction"];
        let native: kaspa_consensus_core::tx::Transaction =
            rpc::to_native_transaction(transaction)?.try_into()?;
        ensure!(
            native.id().to_string() == expected,
            "mempool transaction identity differs"
        );
        let frozen: kaspa_consensus_core::tx::Transaction =
            rpc::to_native_transaction(&prepared["transaction"])?.try_into()?;
        ensure!(
            native.version == frozen.version
                && native.inputs == frozen.inputs
                && native.outputs == frozen.outputs
                && native.lock_time == frozen.lock_time
                && native.subnetwork_id == frozen.subnetwork_id
                && native.gas == frozen.gas
                && native.payload == frozen.payload
                && native.storage_mass() == frozen.storage_mass(),
            "mempool transaction differs from frozen bytes"
        );
        // Orphans are known but not ready for inclusion. Keep normal retry
        // checks active; their presence is not a successful propagation receipt.
        Ok(!response["mempoolEntry"]["isOrphan"]
            .as_bool()
            .context("mempool orphan status missing")?)
    }

    pub fn is_confirmed(&self, prepared: &Value) -> Result<bool> {
        self.state()?;
        let outputs = prepared["transaction"]["outputs"]
            .as_array()
            .context("outputs missing")?;
        ensure!(
            serde_json::to_vec(prepared)?.len() <= self.limits.max_response_bytes,
            "confirmation proof exceeds byte budget"
        );
        let mut addresses = BTreeSet::new();
        let mut expected = BTreeMap::new();
        for (i, o) in outputs.iter().enumerate() {
            if o["scriptPublicKey"]["version"] != 0 {
                continue;
            }
            if let Ok(s) = hex::decode(
                o["scriptPublicKey"]["scriptPublicKey"]
                    .as_str()
                    .unwrap_or(""),
            ) && let Ok(a) = address(&s)
            {
                addresses.insert(a);
                expected.insert(i, o);
            }
        }
        if addresses.is_empty() {
            return Ok(false);
        }
        let v = self
            .rpc
            .call("getUtxosByAddresses", &json!({"addresses":addresses}))?;
        for row in v["entries"].as_array().context("UTXO rows missing")? {
            if row["outpoint"]["transactionId"] != prepared["txid"] {
                continue;
            }
            let i = uint(&row["outpoint"]["index"])? as usize;
            if let Some(o) = expected.get(&i) {
                let e = &row["utxoEntry"];
                if e["scriptPublicKey"] == o["scriptPublicKey"]
                    && uint(&e["amount"])? == uint(&o["amount"])?
                    && e["covenantId"] == o["covenant"]["covenantId"]
                    && e["isCoinbase"] == false
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    pub fn reorg_unconfirmed(&self, p: &Value) -> Result<bool> {
        let Some(snapshots) = p["input_utxos"].as_array() else {
            return Ok(false);
        };
        let Some(addresses) = p["input_addresses"].as_array() else {
            return Ok(false);
        };
        ensure!(
            !snapshots.is_empty()
                && !addresses.is_empty()
                && serde_json::to_vec(p)?.len() <= self.limits.max_response_bytes,
            "invalid or oversized reorg input proof"
        );
        ensure!(
            addresses
                .iter()
                .all(|v| v.as_str().is_some_and(|s| s.starts_with("kaspa:"))),
            "invalid input address"
        );
        let inputs = p["inputs"]
            .as_array()
            .context("reorg input identities missing")?;
        ensure!(
            inputs.len() == snapshots.len(),
            "input snapshot count differs"
        );
        let mut expected = BTreeMap::new();
        for (s, p) in snapshots.iter().zip(inputs) {
            let id = hex32(&s["outpoint"]["transactionId"])?;
            let i = uint(&s["outpoint"]["index"])?;
            ensure!(
                i <= u32::MAX as u64 && p == &json!({"txid":id,"index":i}),
                "reorg input identity differs"
            );
            ensure!(
                expected
                    .insert((id.to_owned(), i), s["utxoEntry"].clone())
                    .is_none(),
                "duplicate input snapshot"
            );
        }
        let response = self
            .rpc
            .call("getUtxosByAddresses", &json!({"addresses":addresses}))?;
        let rows = response["entries"]
            .as_array()
            .context("UTXO response missing")?;
        ensure!(rows.len() <= 10000, "UTXO capacity exceeded");
        let mut seen = BTreeSet::new();
        let mut proven = false;
        for row in rows {
            let point = (
                hex32(&row["outpoint"]["transactionId"])?.to_owned(),
                uint(&row["outpoint"]["index"])?,
            );
            ensure!(seen.insert(point.clone()), "duplicate UTXO");
            if let Some(before) = expected.get(&point) {
                let live = &row["utxoEntry"];
                if before["isCoinbase"] == false
                    && live["isCoinbase"] == false
                    && before["scriptPublicKey"] == live["scriptPublicKey"]
                    && before["covenantId"] == live["covenantId"]
                    && uint(&before["amount"])? == uint(&live["amount"])?
                {
                    proven = true
                }
            }
        }
        Ok(proven)
    }
}
