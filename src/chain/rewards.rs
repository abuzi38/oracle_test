//! Reconstruct payment heads only from accepted transactions and pinned programs.
use super::*;
impl Chain {
    pub fn reward_spends(&self, store: &Store, events: &[Value]) -> Result<Vec<Value>> {
        let known = store.reward_attempt_inputs()?;
        let mut spends = vec![];
        for event in events {
            let mut relevant = vec![];
            for input in event["transaction"]["inputs"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let p = &input["previousOutpoint"];
                if let (Some(id), Some(index)) = (p["transactionId"].as_str(), p["index"].as_i64())
                    && known.contains(&(id.to_owned(), index))
                {
                    relevant.push(p.clone());
                }
            }
            if relevant.is_empty() {
                continue;
            }
            let native: kaspa_consensus_core::tx::Transaction =
                rpc::to_native_transaction(&event["transaction"])?.try_into()?;
            ensure!(
                native.id().to_string() == text(&event["txid"])?,
                "accepted reward-input spend ID differs"
            );
            for input in relevant {
                spends.push(
                    json!({"input":input,"txid":event["txid"],"anchor":event["accepting_block"]}),
                );
            }
        }
        Ok(spends)
    }

    pub fn reward_updates(
        &self,
        store: &Store,
        events: &[Value],
        jobs: &[Value],
    ) -> Result<Vec<Value>> {
        let mut heads = store
            .reward_heads()?
            .into_iter()
            .map(|h| Ok((text(&h["payment_id"])?.to_owned(), h)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        let paid_jobs = jobs
            .iter()
            .filter(|j| j["manifest"]["payment"].is_object())
            .map(|j| Ok((text(&j["discovered_txid"])?.to_owned(), j)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        let mut updates = vec![];
        for event in events {
            let txid = hex32(&event["txid"])?;
            if let Some(job) = paid_jobs.get(txid) {
                let head =
                    crate::governance::genesis_head(&job["manifest"], txid, &event["transaction"])?;
                let previous = heads
                    .insert(txid.to_owned(), head.clone())
                    .unwrap_or(Value::Null);
                ensure!(
                    previous.is_null() || previous == head,
                    "payment genesis identity changed"
                );
                if previous.is_null() {
                    updates.push(json!({"payment_id":txid,"txid":txid,"anchor":event["accepting_block"],"previous":null,"next":head}));
                }
                continue;
            }
            // Match an exact current outpoint before parsing a claim; an unrelated
            // invalid payload must never poison the accepted scan cursor.
            let candidates = heads
                .iter()
                .filter(|(_, h)| {
                    h["closed"] != true
                        && event["transaction"]["inputs"].as_array().is_some_and(|a| {
                            a.iter()
                                .any(|i| i["previousOutpoint"] == h["utxo"]["outpoint"])
                        })
                })
                .map(|(id, h)| (id.clone(), h.clone()))
                .collect::<Vec<_>>();
            if !candidates.is_empty() {
                let native: kaspa_consensus_core::tx::Transaction =
                    rpc::to_native_transaction(&event["transaction"])?.try_into()?;
                ensure!(
                    native.id().to_string() == txid,
                    "accepted payment transaction ID differs"
                );
            }
            for (id, previous) in candidates {
                let mut next = crate::governance::advance_head(&previous, &event["transaction"])?;
                if next["closed"] == true {
                    next["closed_anchor"] = event["accepting_block"].clone();
                }
                heads.insert(id.clone(), next.clone());
                updates.push(json!({"payment_id":id,"txid":txid,"anchor":event["accepting_block"],"previous":previous,"next":next}));
            }
        }
        Ok(updates)
    }
}
impl Chain {
    pub fn current_reward_payment(&self, head: &Value) -> Result<Value> {
        self.state()?;
        let expected = &head["utxo"];
        let address = address(&hex::decode(text(
            &expected["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"],
        )?)?)?;
        let response = self
            .rpc
            .call("getUtxosByAddresses", &json!({"addresses":[address]}))?;
        let rows = response["entries"]
            .as_array()
            .context("payment UTXOs missing")?;
        ensure!(
            rows.len() <= 10000,
            "payment UTXO response exceeds capacity"
        );
        let matching = rows
            .iter()
            .filter(|r| r["outpoint"] == expected["outpoint"])
            .collect::<Vec<_>>();
        ensure!(matching.len() == 1, "current payment spent or missing");
        let row = matching[0];
        let a = &row["utxoEntry"];
        let b = &expected["utxoEntry"];
        ensure!(
            a["isCoinbase"] == false
                && a["scriptPublicKey"] == b["scriptPublicKey"]
                && a["covenantId"] == b["covenantId"]
                && uint(&a["amount"])? == uint(&b["amount"])?,
            "payment proof identity changed"
        );
        Ok(row.clone())
    }
    /// Receipt availability is checked independently of its cached creation
    /// descriptor. An absent UTXO defers the claim; it never creates a new answer.
    pub fn current_answer_receipt(&self, expected: &Value) -> Result<Option<Value>> {
        let u = &expected["utxoEntry"];
        let target = address(&hex::decode(text(
            &u["scriptPublicKey"]["scriptPublicKey"],
        )?)?)?;
        let response = self
            .rpc
            .call("getUtxosByAddresses", &json!({"addresses":[target]}))?;
        let rows = response["entries"]
            .as_array()
            .context("receipt UTXOs missing")?;
        let matching: Vec<_> = rows
            .iter()
            .filter(|r| {
                r["utxoEntry"]["scriptPublicKey"] == u["scriptPublicKey"]
                    && r["utxoEntry"]["covenantId"] == u["covenantId"]
            })
            .collect();
        ensure!(matching.len() <= 1, "receipt UTXO ambiguous");
        let Some(row) = matching.first() else {
            return Ok(None);
        };
        let live = &row["utxoEntry"];
        ensure!(
            live["isCoinbase"] == false
                && live["scriptPublicKey"] == u["scriptPublicKey"]
                && live["covenantId"] == u["covenantId"]
                && uint(&live["amount"])? == uint(&u["amount"])?
                && uint(&live["blockDaaScore"])? > 0,
            "receipt identity or confirmation differs"
        );
        Ok(Some((*row).clone()))
    }

    pub fn current_governance_stake(&self, registration: &Value, node_key: &str) -> Result<Value> {
        self.find_governance_stake(registration, node_key)?
            .context("canonical stake missing")
    }
    /// Discover only canonically authenticated, live stake-attestation gates.
    pub fn find_governance_stake(
        &self,
        registration: &Value,
        node_key: &str,
    ) -> Result<Option<Value>> {
        let chain_state = self.state()?;
        let configured = registration;
        ensure!(configured["protocol"] == 4, "unsupported stake protocol");
        let mut state = crate::attested::builder::stake_from_descriptor(configured)?;
        let network = crate::governance::network_id(&self.network);
        ensure!(
            state.network == network && hex::encode(state.node) == node_key,
            "stake owner or network differs"
        );
        let artifacts = crate::attested::artifacts()?;
        let builder = artifacts.builder()?;
        let cid = hex::encode(crate::attested::builder::canonical_stake_id(
            &builder, &state,
        )?);
        ensure!(
            configured["gate"]["utxoEntry"]["covenantId"] == cid,
            "stake does not descend from canonical owner genesis"
        );
        let mut births = BTreeSet::from([0, state.birth_daa]);
        if let Ok(birth) = uint(&configured["gate"]["utxoEntry"]["blockDaaScore"]) {
            births.insert(birth);
        }
        let mut programs = vec![];
        for birth in births {
            state.birth_daa = birth;
            let gate = builder.genesis_output(
                crate::attested::STAKE_ACTOR,
                state.to_state()?,
                crate::attested::CARRIER,
            )?;
            let token = builder.genesis_output(
                crate::attested::TOKEN_ACTOR,
                crate::attested::builder::locked_token_state(&builder, &state)?,
                crate::attested::CARRIER,
            )?;
            programs.push((birth, gate.script_public_key, token.script_public_key));
        }
        let addresses = programs
            .iter()
            .flat_map(|(_, g, t)| [g, t])
            .map(|s| address(s.script()))
            .collect::<Result<BTreeSet<_>>>()?;
        let response = self
            .rpc
            .call("getUtxosByAddresses", &json!({"addresses": addresses}))?;
        let rows = response["entries"]
            .as_array()
            .context("stake UTXOs missing")?;
        ensure!(rows.len() <= 10000, "stake response exceeds capacity");
        let mut found = vec![];
        for (birth, gate, token) in programs {
            for row in rows {
                let u = &row["utxoEntry"];
                if row["outpoint"]["index"] != 0
                    || u["covenantId"] != cid
                    || u["isCoinbase"] != false
                    || uint(&u["amount"])? != crate::attested::CARRIER
                    || u["scriptPublicKey"]
                        != json!({"version":0,"scriptPublicKey":hex::encode(gate.script())})
                {
                    continue;
                }
                let paired: Vec<_> = rows.iter().filter(|r| {
                    r["outpoint"]["transactionId"] == row["outpoint"]["transactionId"]
                    && r["outpoint"]["index"] == 1 && r["utxoEntry"]["isCoinbase"] == false
                    && r["utxoEntry"]["covenantId"] == TOKEN_ID
                    && r["utxoEntry"]["scriptPublicKey"] == json!({"version":0,"scriptPublicKey":hex::encode(token.script())})
                }).collect();
                ensure!(
                    paired.len() == 1,
                    "canonical stake token missing or ambiguous"
                );
                let native_birth = uint(&u["blockDaaScore"])?;
                ensure!(
                    native_birth > 0
                        && uint(&paired[0]["utxoEntry"]["blockDaaScore"])? == native_birth,
                    "stake pair creation differs"
                );
                // The gate has the fixed 1 KAS carrier checked above. The
                // locked token preserves its original native carrier, which
                // may be below 1 KAS; its canonical script binds token amount.
                ensure!(
                    uint(&paired[0]["utxoEntry"]["amount"])? > 0,
                    "stake token native carrier must be positive"
                );
                let origin = if birth == 0 { native_birth } else { birth };
                ensure!(
                    origin <= native_birth,
                    "stake origin exceeds current output birth"
                );
                let mut value = configured.clone();
                value["gate"] = row.clone();
                value["token"] = paired[0].clone();
                value["birth_daa"] = birth.to_string().into();
                value["original_birth_daa"] = origin.to_string().into();
                value["mature"] = (uint(&chain_state["virtualDaaScore"])?
                    > origin
                        .checked_add(crate::attested::MATURITY_DAA)
                        .context("stake age overflow")?)
                .into();
                found.push(value);
            }
        }
        ensure!(found.len() <= 1, "canonical stake ambiguous");
        Ok(found.pop())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct StakeRpc(Vec<Value>);
    impl rpc::Rpc for StakeRpc {
        fn call(&self, method: &str, _: &Value) -> Result<Value> {
            match method {
                "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                "getBlockDagInfo" => Ok(
                    json!({"networkName":"kaspa-mainnet","pastMedianTime":now()*1000,"virtualDaaScore":500_000_001}),
                ),
                "getUtxosByAddresses" => Ok(json!({"entries":self.0})),
                _ => anyhow::bail!("unexpected stake-read RPC"),
            }
        }
    }

    fn fixture(carrier: u64) -> Result<(Value, Vec<Value>, String)> {
        let key = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
        let stake = crate::attested::StakeState::new(
            crate::governance::network_id("kaspa-mainnet"),
            hex::decode(key)?.try_into().unwrap(),
            crate::attested::MIN_STAKE,
            crate::attested::Outpoint {
                txid: [7; 32],
                index: 0,
            },
        )?;
        let artifacts = crate::attested::artifacts()?;
        let builder = artifacts.builder()?;
        let cid = hex::encode(crate::attested::builder::canonical_stake_id(
            &builder, &stake,
        )?);
        let gate = builder.genesis_output(
            crate::attested::STAKE_ACTOR,
            stake.to_state()?,
            crate::attested::CARRIER,
        )?;
        let token = builder.genesis_output(
            crate::attested::TOKEN_ACTOR,
            crate::attested::builder::locked_token_state(&builder, &stake)?,
            carrier,
        )?;
        let proof = |index: u32,
                     amount: u64,
                     script: &kaspa_consensus_core::tx::ScriptPublicKey,
                     covenant: &str| json!({"outpoint":{"transactionId":"11".repeat(32),"index":index},"utxoEntry":{"amount":amount.to_string(),"scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(script.script())},"blockDaaScore":"500000000","isCoinbase":false,"covenantId":covenant}});
        let gate = proof(0, crate::attested::CARRIER, &gate.script_public_key, &cid);
        let token = proof(1, carrier, &token.script_public_key, TOKEN_ID);
        let registration = json!({"protocol":4,"network_id":hex::encode(stake.network),"node_key":key,"amount_raw":stake.amount_atoms.to_string(),"birth_daa":"0","genesis_author":{"transactionId":"07".repeat(32),"index":0},"gate":gate,"token":token});
        Ok((registration, vec![gate, token], key.into()))
    }

    #[test]
    fn canonical_stake_accepts_positive_token_carrier_below_one_kas() -> Result<()> {
        for carrier in [1, 70_040_020, 100_000_000, 200_000_000] {
            let (registration, rows, key) = fixture(carrier)?;
            let chain = Chain::new(Arc::new(StakeRpc(rows)), std::path::Path::new("/unused"));
            let found = chain.current_governance_stake(&registration, &key)?;
            assert_eq!(uint(&found["token"]["utxoEntry"]["amount"])?, carrier);
            assert_eq!(found["amount_raw"], crate::attested::MIN_STAKE.to_string());
            assert_eq!(found["original_birth_daa"], "500000000");
        }
        Ok(())
    }

    #[test]
    fn smaller_token_carrier_keeps_live_pair_and_identity_checks() -> Result<()> {
        let (registration, rows, key) = fixture(70_040_020)?;
        for (field, value) in [
            ("amount", json!("0")),
            ("covenantId", json!("22".repeat(32))),
            ("blockDaaScore", json!("500000001")),
            ("isCoinbase", json!(true)),
            (
                "scriptPublicKey",
                json!({"version":0,"scriptPublicKey":"aa20"}),
            ),
        ] {
            let mut changed = rows.clone();
            changed[1]["utxoEntry"][field] = value;
            let chain = Chain::new(Arc::new(StakeRpc(changed)), std::path::Path::new("/unused"));
            assert!(
                chain.current_governance_stake(&registration, &key).is_err(),
                "accepted modified token {field}"
            );
        }
        let mut changed = rows;
        changed[0]["utxoEntry"]["amount"] = json!("70040020");
        let chain = Chain::new(Arc::new(StakeRpc(changed)), std::path::Path::new("/unused"));
        assert!(chain.find_governance_stake(&registration, &key)?.is_none());
        Ok(())
    }
}
