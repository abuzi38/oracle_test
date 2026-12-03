use super::*;
impl WalletState {
    pub fn touches_own(&self, _chain: &Chain, store: &Store, events: &[Value]) -> Result<bool> {
        if events.is_empty() {
            return Ok(false);
        }
        let mut known = store
            .wallet_cells()?
            .iter()
            .map(point)
            .collect::<Result<BTreeSet<_>>>()?;
        known.extend(store.reserved_inputs()?);
        let ordinary = ordinary(&self.node_key);
        for event in events {
            let tx = &event["transaction"];
            if !token_hints(tx, &self.node_key)?.is_empty()
                || rows(&tx["outputs"])
                    .iter()
                    .any(|o| o["scriptPublicKey"] == ordinary)
            {
                return Ok(true);
            }
            for input in rows(&tx["inputs"]) {
                if let Ok(p) = point(&json!({"outpoint":input["previousOutpoint"]}))
                    && known.contains(&p)
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    pub fn deltas(&self, chain: &Chain, store: &Store, events: &[Value]) -> Result<Value> {
        self.check_chain(chain)?;
        if events.is_empty() {
            return Ok(json!({"upserts":[],"spent":[],"hints":[],"local_effect":false}));
        }
        let local_effect = self.touches_own(chain, store, events)?;
        let mut known = store
            .wallet_cells()?
            .iter()
            .map(point)
            .collect::<Result<BTreeSet<_>>>()?;
        let mut spent = BTreeSet::new();
        let mut upserts = BTreeMap::new();
        let mut hints = vec![];
        let ordinary = ordinary(&self.node_key);
        for event in events {
            let tx = &event["transaction"];
            let txid = hex32(&event["txid"])?;
            for input in rows(&tx["inputs"]) {
                if let Ok(p) = point(&json!({"outpoint":input["previousOutpoint"]})) {
                    if known.contains(&p) {
                        spent.insert(p.clone());
                    }
                    upserts.remove(&p);
                }
            }
            let mut wanted: BTreeMap<usize, (String, Option<String>)> = BTreeMap::new();
            for (i, a) in token_hints(tx, &self.node_key)? {
                wanted.insert(i, ("soluni504e".into(), Some(a)));
            }
            for (i, o) in rows(&tx["outputs"]).iter().enumerate() {
                if o["scriptPublicKey"] == ordinary
                    && (o["covenant"].is_null()
                        || o["covenant"].as_object().is_some_and(|m| m.is_empty()))
                {
                    wanted.insert(i, ("kas".into(), None));
                }
            }
            if wanted.is_empty() {
                continue;
            }
            let mut addresses = vec![];
            for (i, (asset, _)) in &wanted {
                addresses.push(if asset == "kas" {
                    self.address.clone()
                } else {
                    address(&hex::decode(
                        tx["outputs"][*i]["scriptPublicKey"]["scriptPublicKey"]
                            .as_str()
                            .context("wallet output script")?,
                    )?)?
                });
            }
            let live = self.live(chain, &addresses)?;
            for (index, (asset, amount)) in wanted {
                let output = &tx["outputs"][index];
                let expected = if asset == "soluni504e" {
                    json!(TOKEN_ID)
                } else {
                    Value::Null
                };
                if output["covenant"]["covenantId"] != expected {
                    continue;
                }
                let mut hint = json!({
                "outpoint":{
                "transactionId":txid,
                "index":index
                },
                "utxoEntry":{
                "amount":output[
                "amount"
                ],
                "blockDaaScore":"0",
                "isCoinbase":false,
                "scriptPublicKey":output[
                "scriptPublicKey"
                ]
                },
                "asset":asset
                });
                if !expected.is_null() {
                    hint["utxoEntry"]["covenantId"] = expected.clone();
                }
                if let Some(amount) = &amount {
                    hint["amount_raw"] = json!(amount);
                }
                hints.push(hint);
                let p = (txid.to_owned(), index as i64);
                let matches: Vec<_> = live
                    .iter()
                    .filter(|r| point(r).ok().as_ref() == Some(&p))
                    .collect();
                if matches.len() != 1 {
                    continue;
                }
                let row = matches[0];
                let entry = &row["utxoEntry"];
                if entry["isCoinbase"] != false
                    || entry["covenantId"] != expected
                    || entry["scriptPublicKey"] != output["scriptPublicKey"]
                    || uint(&entry["amount"])? != uint(&output["amount"])?
                {
                    continue;
                }
                let mut stored =
                    json!({"outpoint":row["outpoint"],"utxoEntry":entry,"asset":asset});
                if let Some(amount) = amount {
                    stored["amount_raw"] = json!(amount);
                }
                upserts.insert(p.clone(), stored);
                known.insert(p);
            }
        }
        Ok(json!({
        "upserts":upserts.into_values().collect::<Vec<_>>(),
        "spent":spent.iter().map(point_value).collect::<Vec<_>>(),
        "hints":hints,
        "local_effect":local_effect
        }))
    }
    pub fn current(
        &self,
        chain: &Chain,
        store: &Store,
        excluded: &BTreeSet<Point>,
    ) -> Result<Vec<Value>> {
        self.check_chain(chain)?;
        chain.state()?;
        let stored = store.wallet_cells()?;
        let mut addresses = vec![self.address.clone()];
        let mut identities = BTreeMap::new();
        for hint in &stored {
            let identity = self.identity_for(chain, hint)?;
            if !identity.covenant.is_null() {
                addresses.push(address(&hex::decode(
                    identity.script["scriptPublicKey"]
                        .as_str()
                        .context("script")?,
                )?)?);
            }
            identities.insert(point(hint)?, identity);
        }
        let live = self.live(chain, &addresses)?;
        let mut by_point = BTreeMap::new();
        for row in &live {
            ensure!(
                by_point.insert(point(row)?, row).is_none(),
                "duplicate live wallet output"
            );
        }
        let mut result = vec![];
        let ordinary = ordinary(&self.node_key);
        for row in &live {
            let e = &row["utxoEntry"];
            if !excluded.contains(&point(row)?)
                && e["isCoinbase"] == false
                && e["covenantId"].is_null()
                && e["scriptPublicKey"] == ordinary
            {
                result.push(json!({"outpoint":row["outpoint"],"utxoEntry":e,"asset":"kas"}));
            }
        }
        for hint in &stored {
            let p = point(hint)?;
            if excluded.contains(&p) {
                continue;
            }
            let identity = &identities[&p];
            if identity.covenant.is_null() {
                continue;
            }
            let Some(row) = by_point.get(&p) else {
                continue;
            };
            let e = &row["utxoEntry"];
            if matches_identity(e, identity)
                && uint(&e["amount"])? == uint(&hint["utxoEntry"]["amount"])?
            {
                result.push(restored(row, identity));
            }
        }
        Ok(result)
    }
    pub fn revalidate(&self, chain: &Chain, candidates: &[Value]) -> Result<Vec<Value>> {
        self.check_chain(chain)?;
        chain.state()?;
        let mut expected = BTreeMap::new();
        let mut addresses = vec![];
        for hint in candidates {
            let p = point(hint)?;
            let identity = self.identity_for(chain, hint)?;
            addresses.push(address(&hex::decode(
                identity.script["scriptPublicKey"]
                    .as_str()
                    .context("wallet script")?,
            )?)?);
            if let Some(old) = expected.insert(p, identity.clone()) {
                ensure!(old == identity, "conflicting recovery wallet hints");
            }
        }
        let mut result = vec![];
        let mut seen = BTreeSet::new();
        for row in self.live(chain, &addresses)? {
            let p = point(&row)?;
            ensure!(seen.insert(p.clone()), "duplicate recovery UTXO response");
            let Some(identity) = expected.get(&p) else {
                continue;
            };
            ensure!(
                matches_identity(&row["utxoEntry"], identity),
                "recovery UTXO ownership or lineage differs"
            );
            protocol::money(&row["utxoEntry"]["amount"])?;
            result.push(restored(&row, identity));
        }
        Ok(result)
    }
}
