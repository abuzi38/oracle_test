use super::*;
impl WalletState {
    /// Public snapshots augment the balance display and explicit stake discovery.
    /// Automatic job funding uses independently observed local cells.
    pub fn balance_with_indexers(
        &self,
        chain: &Chain,
        store: &Store,
        excluded: &BTreeSet<Point>,
    ) -> Result<Value> {
        self.balance_with_reader(
            chain,
            store,
            excluded,
            &crate::wallet::token_index::PublicReader,
        )
    }

    pub fn balance_with_reader(
        &self,
        chain: &Chain,
        store: &Store,
        excluded: &BTreeSet<Point>,
        reader: &dyn crate::wallet::token_index::Reader,
    ) -> Result<Value> {
        use crate::wallet::token_index::Source;
        // Include reserved tokens in the contradiction check: reservation affects
        // availability, not whether a complete indexer snapshot must list a cell.
        let locally_known = self.current(chain, store, &BTreeSet::new())?;
        let mut known = 0u128;
        let mut kas = 0u128;
        let mut kas_outputs = vec![];
        for row in &locally_known {
            if excluded.contains(&point(row)?) {
                continue;
            }
            if row["asset"] == "kas" {
                kas += uint(&row["utxoEntry"]["amount"])? as u128;
                kas_outputs.push(row.clone());
            } else if row["asset"] == "soluni504e" {
                known += protocol::money(&row["amount_raw"])? as u128;
            }
        }
        let mut result = self.identity.clone();
        merge(
            &mut result,
            &json!({
                "kas_atomic": kas.to_string(),
                "kas_basis": "current ordinary same-key KAS UTXOs",
                "token_id": TOKEN_ID,
                "decimals": 8,
                "known_soluni504e_atomic": known.to_string(),
                "token_history_complete": false,
                "soluni504e_atomic": null,
                "soluni504e_total_atomic": null,
                "soluni504e_reserved_atomic": null,
                "token_balance_available": false,
                "token_balance_source": null,
                "token_balance_basis": "indexer_snapshot_locally_verified",
                "token_index_complete": false,
                "token_balance_reason": "No complete token snapshot could be verified against the local Kaspa node.",
                "outputs": kas_outputs,
            }),
        );
        // The snapshot reader receives consensus state from our synchronized
        // mainnet node, never an indexer's untrusted view of network freshness.
        let dag = chain.state()?;
        for source in [Source::Kasvio, Source::Kascov] {
            let verified = reader
                .read(source, &self.node_key, &dag)
                .and_then(|snapshot| {
                    self.verify_token_snapshot(chain, snapshot, excluded, &locally_known)
                });
            let Ok((total, reserved, cells)) = verified else {
                continue;
            };
            let label = match source {
                Source::Kasvio => "kasvio",
                Source::Kascov => "kascov",
            };
            let mut outputs = kas_outputs.clone();
            outputs.extend(cells);
            merge(
                &mut result,
                &json!({
                    "soluni504e_atomic": (total - reserved).to_string(),
                    "soluni504e_total_atomic": total.to_string(),
                    "soluni504e_reserved_atomic": reserved.to_string(),
                    "token_balance_available": true,
                    "token_balance_source": label,
                    "token_basis": "complete indexer snapshot with every listed output verified against local consensus",
                    "token_index_complete": true,
                    "token_balance_reason": null,
                    "outputs": outputs,
                }),
            );
            break;
        }
        Ok(result)
    }

    fn verify_token_snapshot(
        &self,
        chain: &Chain,
        snapshot: crate::wallet::token_index::Snapshot,
        excluded: &BTreeSet<Point>,
        locally_known: &[Value],
    ) -> Result<(u128, u128, Vec<Value>)> {
        let mut expected = BTreeMap::new();
        let mut addresses = vec![];
        let mut total = 0u128;
        let key = hex::decode(&self.node_key)?;
        for candidate in snapshot.cells {
            let p = point(&candidate)?;
            let amount = protocol::money(&candidate["amount_raw"])?;
            ensure!(amount > 0, "positive indexer token amount required");
            let script = json!({"version":0,"scriptPublicKey":hex::encode(spk(&token_program(amount, &key, 0)?))});
            let entry = &candidate["utxoEntry"];
            ensure!(
                candidate["asset"] == "soluni504e"
                    && entry["scriptPublicKey"] == script
                    && entry["covenantId"] == TOKEN_ID
                    && entry["isCoinbase"] == false,
                "indexer token ownership or profile differs"
            );
            // Primary indexers may not know the native carrier amount. A
            // provided amount remains a claim that must match the local node.
            if !entry["amount"].is_null() {
                uint(&entry["amount"])?;
            }
            total = total
                .checked_add(amount as u128)
                .context("token snapshot sum overflow")?;
            addresses.push(address(&hex::decode(
                script["scriptPublicKey"].as_str().unwrap(),
            )?)?);
            ensure!(
                expected.insert(p, candidate).is_none(),
                "duplicate indexer token output"
            );
        }
        ensure!(
            total == snapshot.total,
            "indexer token total differs from listed outputs"
        );
        for known in locally_known
            .iter()
            .filter(|row| row["asset"] == "soluni504e")
        {
            ensure!(
                expected.contains_key(&point(known)?),
                "complete token snapshot omits a known live output"
            );
        }
        let mut live = BTreeMap::new();
        for row in self.live(chain, &addresses)? {
            ensure!(
                live.insert(point(&row)?, row).is_none(),
                "duplicate local token output"
            );
        }
        let mut cells = vec![];
        let mut reserved = 0u128;
        for (p, candidate) in expected {
            let row = live
                .get(&p)
                .context("indexer token output is spent or unavailable")?;
            let actual = &row["utxoEntry"];
            let claimed = &candidate["utxoEntry"];
            ensure!(
                actual["scriptPublicKey"] == claimed["scriptPublicKey"]
                    && actual["covenantId"] == TOKEN_ID
                    && actual["isCoinbase"] == false,
                "local token output identity differs"
            );
            let carrier = uint(&actual["amount"])?;
            if !claimed["amount"].is_null() {
                ensure!(
                    uint(&claimed["amount"])? == carrier,
                    "token carrier amount differs"
                );
            }
            if excluded.contains(&p) {
                reserved = reserved
                    .checked_add(protocol::money(&candidate["amount_raw"])? as u128)
                    .context("reserved token total overflow")?;
            } else {
                // Never preserve untrusted carrier values or birth scores.
                cells.push(json!({"asset":"soluni504e", "amount_raw":candidate["amount_raw"], "outpoint":row["outpoint"], "utxoEntry":actual}));
            }
        }
        Ok((total, reserved, cells))
    }

    pub fn balance(
        &self,
        chain: &Chain,
        store: &Store,
        excluded: &BTreeSet<Point>,
    ) -> Result<Value> {
        let outputs = self.current(chain, store, excluded)?;
        let mut kas = 0u128;
        let mut token = 0u128;
        for row in &outputs {
            if row["asset"] == "kas" {
                kas += uint(&row["utxoEntry"]["amount"])? as u128;
            } else if row["asset"] == "soluni504e" {
                token += protocol::money(&row["amount_raw"])? as u128;
            }
        }
        let mut result = self.identity.clone();
        merge(
            &mut result,
            &json!({
            "token_id":TOKEN_ID,
            "decimals":8,
            "kas_atomic":kas.to_string(),
            "soluni504e_atomic":token.to_string(),
            "kas_basis":"current ordinary same-key KAS UTXOs",
            "token_basis":"observed accepted DAG transfers, current UTXO scripts and covenant ID",
            "token_history_complete":false,
            "outputs":outputs
            }),
        );
        Ok(result)
    }
}
