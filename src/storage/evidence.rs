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

#[cfg(test)]
mod tests {
    use super::*;
    fn h(n: u64) -> String {
        format!("{n:064x}")
    }
    fn payload(tx: u64, amount: &str, birth: &str) -> Value {
        json!({"txid":h(tx),"transaction":{"outputs":[]},"inputs":[],
            "stake_state":{"protocol":5,"amount_raw":amount,"birth_daa":birth,
                "genesis_atoms":"300000000000","genesis_author":{"transactionId":h(900),"index":0},
                "gate":{"utxoEntry":{"covenantId":h(800)}},"token":{"public":"proof"}}})
    }
    #[test]
    fn v5_amount_and_birth_lineages_and_receipt_payloads_survive_real_pruning() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("evidence.sqlite");
        let s = Store::open(&path, None)?;
        let mut expected = Vec::new();
        for (tx, amount, birth) in [
            (1, "300000000000", "0"),
            (2, "700000000000", "0"),
            (3, "700000000000", "101"),
        ] {
            let p = payload(tx, amount, birth);
            s.save_wallet_transaction(&p, "prepared")?;
            s.mark_wallet_transaction(&h(tx), "expired")?;
            expected.push(p);
        }
        let receipt = json!({
        "txid":h(4),
        "transaction":{
        "outputs":[
        {
        "receipt":"public"
        }
        ]
        },
        "inputs":[

        ],
        "envelope":{
        "stake":{
        "amount":"3000"
        },
        "answer":{
        "value":"42"
        }
        }
        });
        s.save_wallet_transaction(&receipt, "prepared")?;
        s.mark_wallet_transaction(&h(4), "expired")?;
        expected.push(receipt);
        let withdraw = json!({"txid":h(5),"transaction":{"outputs":["refund"]},"inputs":[],"stake_operation":"stake-v5-withdraw"});
        s.save_wallet_transaction(&withdraw, "prepared")?;
        s.mark_wallet_transaction(&h(5), "expired")?;
        expected.push(withdraw);
        s.prune_expired(9_000_000_000)?;
        assert!(s.wallet_transactions(None)?.is_empty());
        assert_eq!(s.v5_stake_descriptors()?.len(), 3);
        assert_eq!(s.fifty_evidence()?, expected);
        s.close()?;
        let s = Store::open(&path, None)?;
        assert_eq!(s.v5_stake_descriptors()?.len(), 3);
        assert_eq!(s.fifty_evidence()?.len(), 5);
        // Metadata is discovery only: stale/expired transactions are not revived
        // as wallet work or funding reservations after restart or a chain rewind.
        assert!(s.wallet_transactions(None)?.is_empty());
        assert!(s.reserved_inputs()?.is_empty());
        Ok(())
    }
    #[test]
    fn pre_upgrade_rows_backfill_before_gc_and_variants_remain_queryable() -> Result<()> {
        let s = Store::open(Path::new(":memory:"), None)?;
        let p = payload(1, "300000000000", "0");
        s.db.execute(
            "INSERT INTO wallet_transactions VALUES(?,?,'expired')",
            params![h(1), canonical(&p)?],
        )?;
        let receipt = json!({
        "txid":h(2),
        "transaction":{
        "outputs":[
        "receipt"
        ]
        },
        "inputs":[

        ],
        "fifty_origin":{
        "stake_origin":{
        "transactionId":h(900),
        "index":0
        }
        },
        "next_states":[
        [
        2,
        "stake",
        {
        "receipt":true
        }
        ]
        ]
        });
        s.db.execute(
            "INSERT INTO fifty_variants VALUES(?,?,?)",
            params![h(2), h(2), canonical(&receipt)?],
        )?;
        s.prune_expired(9_000_000_000)?;
        assert!(s.wallet_transactions(None)?.is_empty());
        assert_eq!(s.v5_stake_descriptors()?, vec![p["stake_state"].clone()]);
        assert_eq!(s.fifty_evidence()?, vec![p, receipt]);
        assert_eq!(
            s.db.query_row("SELECT count(*) FROM fifty_variants", [], |r| r
                .get::<_, i64>(0))?,
            1
        );
        Ok(())
    }
    #[test]
    fn evidence_budget_failure_is_atomic_and_does_not_discard_financial_rows() -> Result<()> {
        let s = Store::open(
            Path::new(":memory:"),
            Some(json!({"max_discovery_evidence_bytes":100})),
        )?;
        let error = s
            .save_wallet_transaction(&payload(1, "1", "0"), "prepared")
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("discovery evidence byte capacity")
        );
        assert!(s.wallet_transactions(None)?.is_empty());
        assert!(s.v5_stake_descriptors()?.is_empty());
        assert!(s.fifty_evidence()?.is_empty());
        Ok(())
    }
}
