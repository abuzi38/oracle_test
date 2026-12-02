//! Paid-job publication and one-shot rewards share the immutable wallet outbox.
use super::*;
use crate::{
    governance::{PaymentState, Tree, claim_key},
    wallet::operator,
};
use num_traits::ToPrimitive;

// The priority estimate already targets fast inclusion. Convert its units
// conservatively without adding a percentage premium to answers or claims.
pub(super) fn recommended_fee_milli(estimate: &Value) -> Result<u64> {
    let raw = &estimate["estimate"]["priorityBucket"]["feerate"];
    ensure!(raw.is_string() || raw.is_number(), "fee estimate missing");
    let rate = crate::protocol::decimal(raw.as_str().unwrap_or(&raw.to_string()))?;
    ensure!(
        rate > num_rational::BigRational::from_integer(0.into()),
        "invalid fee rate"
    );
    (rate * num_rational::BigRational::from_integer(1000.into()))
        .ceil()
        .to_integer()
        .to_u64()
        .context("fee rate overflow")
}

struct StakeReadiness {
    checked: Instant,
    available: bool,
    journal: Vec<(Value, Value)>,
}
pub(super) struct Rewards {
    config: Config,
    wallet: Wallet,
    identity: WalletState,
    after: std::cell::RefCell<Option<String>>,
    readiness: std::cell::RefCell<Option<StakeReadiness>>,
}
impl Rewards {
    pub fn new(config: &Config, observe: bool) -> Result<Option<Self>> {
        if observe || (config.governance_registration.is_null() && !config.wallet.is_file()) {
            return Ok(None);
        }
        let wallet = Wallet::new(&config.wallet);
        let identity = WalletState::new(&wallet)?;
        Ok(Some(Self {
            config: config.clone(),
            wallet,
            identity,
            after: std::cell::RefCell::new(None),
            readiness: std::cell::RefCell::new(None),
        }))
    }
    pub(super) fn wallet(&self) -> &Wallet {
        &self.wallet
    }
    /// Resolve only owner-bound canonical stake lineages from config or this
    /// wallet's frozen journal. Authorization always re-reads live RPC evidence;
    /// scheduler readiness alone may reuse a recent result.
    pub(super) fn current_stake(&self, chain: &Chain, store: &Store) -> Result<Option<Value>> {
        let rows = store.stake_descriptors()?;
        let journal = rows
            .iter()
            .map(|row| (row["gate"]["outpoint"].clone(), row["birth_daa"].clone()))
            .collect();
        let result = self.resolve_stake(chain, &rows);
        *self.readiness.borrow_mut() = Some(StakeReadiness {
            checked: Instant::now(),
            available: result.as_ref().is_ok_and(|stake| stake.is_some()),
            journal,
        });
        result
    }
    // Advisory collection readiness may be stale briefly; signing always calls
    // current_stake afresh. A new SQL deposit bypasses the refresh interval.
    pub(super) fn scheduler_ready(&self, chain: &Chain, store: &Store) -> Result<bool> {
        let journal: Vec<_> = store
            .stake_descriptors()?
            .iter()
            .map(|row| (row["gate"]["outpoint"].clone(), row["birth_daa"].clone()))
            .collect();
        if let Some(cached) = self.readiness.borrow().as_ref()
            && cached.checked.elapsed() < Duration::from_secs(5)
            && cached.journal == journal
        {
            return Ok(cached.available);
        }
        Ok(self.current_stake(chain, store)?.is_some())
    }
    fn resolve_stake(&self, chain: &Chain, rows: &[Value]) -> Result<Option<Value>> {
        let mut descriptors = std::collections::BTreeMap::new();
        let mut configured = Vec::new();
        if !self.config.governance_registration.is_null()
            && self.config.governance_registration["protocol"] != 5
        {
            configured.push(self.config.governance_registration.clone());
        }
        configured.extend_from_slice(rows);
        for stake in configured {
            let state = crate::attested::builder::stake_from_descriptor(&stake)?;
            ensure!(
                hex::encode(state.node) == self.identity.node_key,
                "stake belongs to another node"
            );
            let artifacts = crate::attested::artifacts()?;
            let builder = artifacts.builder()?;
            let cid = hex::encode(crate::attested::builder::canonical_stake_id(
                &builder, &state,
            )?);
            ensure!(
                stake["gate"]["utxoEntry"]["covenantId"] == cid,
                "local stake differs from canonical owner genesis"
            );
            // Every frozen continuation records the original birth. Keep all
            // distinct birth candidates: a reorg can return the initial gate.
            descriptors.insert((cid, state.birth_daa), stake);
        }
        let mut live = Vec::new();
        for descriptor in descriptors.values() {
            if let Some(stake) = chain.find_governance_stake(descriptor, &self.identity.node_key)?
                && !live
                    .iter()
                    .any(|r: &Value| r["gate"]["outpoint"] == stake["gate"]["outpoint"])
            {
                live.push(stake);
            }
        }
        ensure!(
            live.len() <= 1,
            "multiple live local stakes; automatic rewards disabled"
        );
        Ok(live.pop())
    }
    fn build(
        &self,
        chain: &Chain,
        store: &Store,
        operation: &str,
        mut request: Value,
    ) -> Result<Value> {
        chain.state()?;
        let mut rows = self
            .identity
            .current(chain, store, &store.reserved_inputs()?)?;
        rows.retain(|r| {
            r["asset"] == "kas"
                && r["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"]
                    == format!("20{}ac", self.identity.node_key)
                && r["utxoEntry"]["covenantId"].is_null()
        });
        rows.sort_by_key(|r| std::cmp::Reverse(uint(&r["utxoEntry"]["amount"]).unwrap_or(0)));
        rows.truncate(self.config.max_funding_inputs);
        let estimate = chain.rpc.call("getFeeEstimate", &json!({}))?;
        let milli = recommended_fee_milli(&estimate)?;
        request["node_key"] = self.identity.node_key.clone().into();
        request["network_id"] =
            hex::encode(crate::governance::network_id(&self.config.network)).into();
        request["fee_rate_milli"] = milli.to_string().into();
        request["max_fee_sompi"] = self.config.max_fee_sompi.to_string().into();
        let mut funding = vec![];
        for row in rows {
            funding.push(row);
            request["funding_utxos"] = json!(funding);
            match self.wallet.call(operation, request.clone()) {
                Ok(mut prepared) => {
                    // All public inputs, including covenant inputs, are attached
                    // by the common operator path before any durable reservation.
                    operator::attach_input_proofs(&mut prepared, &request)?;
                    operator::validate_prepared(&prepared)?;
                    operator::validate_inputs(chain, &prepared)?;
                    prepared["fee_rate_milli"] = milli.to_string().into();
                    return Ok(prepared);
                }
                Err(e) if e.is::<crate::wallet::InsufficientFunding>() => continue,
                Err(e) => return Err(e),
            }
        }
        anyhow::bail!("insufficient unreserved reward publication funding")
    }
    pub fn prepare_round(
        &self,
        publication: &reconcile::Publication<'_>,
        task: &PublicationTask,
    ) -> Result<bool> {
        let record = publication
            .store
            .jobs()?
            .into_iter()
            .find(|r| r["job_id"] == task.record["job_id"])
            .context("paid job removed")?;
        ensure!(
            record["manifest"] == task.record["manifest"]
                && record["discovered_anchor"] == task.record["discovered_anchor"]
                && in_deadline(&record, task.key.1, now())?,
            "paid round changed or expired"
        );
        if publication
            .store
            .get_report(&task.key.0, task.key.1 as i64)?
            .is_some()
        {
            return Ok(true);
        }
        let Some(stake) = self.current_stake(publication.chain, publication.store)? else {
            return Ok(false);
        };
        let reserved = publication.store.reserved_inputs()?;
        for field in ["gate", "token"] {
            let point = &stake[field]["outpoint"];
            if reserved.contains(&(
                text(&point["transactionId"])?.to_owned(),
                i64::try_from(uint(&point["index"])?)?,
            )) {
                return Ok(false);
            }
        }
        publication.chain.check_job(&record)?;
        let head = publication
            .store
            .reward_head(&task.key.0)?
            .context("canonical payment head unavailable")?;
        ensure!(head["closed"] != true, "payment closed");
        let payment: PaymentState = serde_json::from_value(head["state"].clone())?;
        let answer = json!({"round":task.key.1,"observed_at":task.value["collected_at"],"values":task.value["observations"]});
        let mut prepared = self.build(
            publication.chain,
            publication.store,
            "attested-answer",
            json!({"network_id":hex::encode(payment.network),"job_id":task.key.0,
                "answer":answer,"stake":stake,"job_record":record}),
        )?;
        prepared["reward_answer"] = answer.clone();
        prepared["reward_payment_id"] = head["payment_id"].clone();
        prepared["reward_node_key"] = self.identity.node_key.clone().into();
        ensure!(
            !publication.cancellation.is_cancelled() && !task.cancellation.is_cancelled(),
            "paid publication cancelled"
        );
        publication.store.prepare_paid_report(
            &task.key.0,
            task.key.1 as i64,
            &record,
            &prepared,
        )?;
        Ok(true)
    }
    /// At most one new claim per pulse. Already signed attempts are reconciled by
    /// the common outbox and are never rebuilt on a stale Merkle proof.
    pub fn prepare_next_claim(&self, publication: &reconcile::Publication<'_>) -> Result<()> {
        let mut intents = publication.store.reward_claims()?;
        if let Some(after) = self.after.borrow().as_ref() {
            let at = intents
                .iter()
                .position(|i| {
                    i["payment_id"]
                        .as_str()
                        .is_some_and(|id| id > after.as_str())
                })
                .unwrap_or(0);
            intents.rotate_left(at);
        }
        for intent in intents {
            if intent["status"] != "pending" || intent["node_key"] != self.identity.node_key {
                continue;
            }
            let id = text(&intent["payment_id"])?;
            *self.after.borrow_mut() = Some(id.to_owned());
            let Some(head) = publication.store.reward_head(id)? else {
                continue;
            };
            if head["closed"] == true {
                continue;
            }
            let payment: PaymentState = serde_json::from_value(head["state"].clone())?;
            if payment.remaining < crate::governance::REWARD {
                continue;
            }
            let mut tree = Tree::new();
            for key in head["paid_keys"]
                .as_array()
                .context("public claim set missing")?
            {
                let node: [u8; 32] = hex::decode(text(key)?)?
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("invalid paid key"))?;
                tree.insert(claim_key(&payment.network, &payment.job_id, &node));
            }
            ensure!(
                tree.root() == payment.paid_root,
                "reconstructed payment root differs"
            );
            let node: [u8; 32] = hex::decode(&self.identity.node_key)?
                .try_into()
                .map_err(|_| anyhow::anyhow!("invalid node key"))?;
            let Some(stake) = self.current_stake(publication.chain, publication.store)? else {
                return Ok(());
            };
            let reserved = publication.store.reserved_inputs()?;
            let busy = [&stake["gate"], &stake["token"], &head["utxo"]]
                .iter()
                .try_fold(false, |busy, row| -> Result<bool> {
                    Ok(busy
                        || reserved.contains(&(
                            text(&row["outpoint"]["transactionId"])?.to_owned(),
                            i64::try_from(uint(&row["outpoint"]["index"])?)?,
                        )))
                })?;
            if busy {
                continue;
            }
            let daa = uint(&publication.chain.state()?["virtualDaaScore"])?;
            let origin = uint(&stake["original_birth_daa"])?;
            if daa
                <= origin
                    .checked_add(crate::attested::MATURITY_DAA)
                    .context("stake age overflow")?
            {
                continue;
            }
            // A reward uses the receipt of the already published answer. Before
            // acceptance there is no spendable proof and the claim stays pending.
            let Some(receipt) = publication
                .chain
                .current_answer_receipt(&intent["answer"]["receipt"])?
            else {
                continue;
            };
            let mut request = json!({"network_id":hex::encode(payment.network),"stake":stake,
                "payment":{"state":payment,"utxo":publication.chain.current_reward_payment(&head)?},
                "proof_hex":hex::encode(tree.proof(claim_key(&payment.network,&payment.job_id,&node))),
                "answer_hex":intent["answer"]["payload_hex"],"observed_daa_score":daa.to_string(),
                "receipt":{"envelope":intent["answer"]["envelope"],"utxo":receipt}});
            request["registration_utxos"] = json!([
                request["stake"]["gate"],
                request["stake"]["token"],
                request["payment"]["utxo"],
                request["receipt"]["utxo"]
            ]);
            let prepared = self.build(
                publication.chain,
                publication.store,
                "attested-claim",
                request,
            )?;
            ensure!(!publication.cancellation.is_cancelled(), "claim cancelled");
            publication
                .store
                .freeze_reward_claim(id, &self.identity.node_key, &head, &prepared)?;
            publication
                .store
                .mark_wallet_transaction(text(&prepared["txid"])?, "submitted")?;
            if !publication.cancellation.is_cancelled() {
                publication.chain.submit(&prepared)?;
            }
            break;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../tests/support/attested_fixture.rs"]
pub(super) mod attested_fixture;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        chain::{
            contracts::{Contracts, TOKEN_ID, spk},
            rpc::Rpc,
        },
        governance,
    };
    use std::{path::PathBuf, sync::Mutex};
    struct Fixture {
        entries: Mutex<Vec<Value>>,
        sends: Mutex<Vec<Value>>,
    }
    impl Rpc for Fixture {
        fn call(&self, method: &str, p: &Value) -> Result<Value> {
            Ok(match method {
                "getInfo" => json!({"isSynced":true,"isUtxoIndexed":true}),
                "getBlockDagInfo" => {
                    json!({"networkName":"kaspa-mainnet","pastMedianTime":now()*1000,"virtualDaaScore":"500864002"})
                }
                "getUtxosByAddresses" => {
                    let wanted = p["addresses"].as_array().context("addresses missing")?;
                    let entries: Vec<_> = self
                        .entries
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|row| {
                            hex::decode(
                                row["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"]
                                    .as_str()
                                    .unwrap_or(""),
                            )
                            .ok()
                            .and_then(|b| crate::chain::contracts::address(&b).ok())
                            .is_some_and(|a| wanted.iter().any(|v| v == &a))
                        })
                        .cloned()
                        .collect();
                    json!({"entries":entries})
                }
                "getFeeEstimate" => json!({"estimate":{"priorityBucket":{"feerate":1}}}),
                "getMempoolEntry" => anyhow::bail!("fixture mempool empty"),
                "submitTransaction" => {
                    self.sends.lock().unwrap().push(p["transaction"].clone());
                    let native: kaspa_consensus_core::tx::Transaction =
                        crate::chain::rpc::to_native_transaction(&p["transaction"])?.try_into()?;
                    let mut entries = self.entries.lock().unwrap();
                    entries.retain(|r| {
                        !p["transaction"]["inputs"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|i| i["previousOutpoint"] == r["outpoint"])
                    });
                    for (index, output) in p["transaction"]["outputs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .enumerate()
                    {
                        entries.push(json!({"outpoint":{"transactionId":native.id().to_string(),"index":index},"utxoEntry":{"amount":output["amount"],"scriptPublicKey":output["scriptPublicKey"],"blockDaaScore":"500864002","isCoinbase":false,"covenantId":output["covenant"]["covenantId"]}}));
                    }
                    json!({"transactionId":native.id().to_string()})
                }
                _ => anyhow::bail!("unexpected fixture RPC {method}"),
            })
        }
    }
    #[test]
    fn priority_fee_is_used_without_premium_and_fractional_milli_is_rounded_up() {
        for (rate, expected) in [("100", 100_000), ("100.0001", 100_001), ("0.0001", 1)] {
            let estimate = json!({"estimate":{"priorityBucket":{"feerate":rate}}});
            assert_eq!(recommended_fee_milli(&estimate).unwrap(), expected);
        }
        assert_eq!(
            recommended_fee_milli(&json!({"estimate":{"priorityBucket":{"feerate":100}}})).unwrap(),
            100_000
        );
        for rate in [
            json!(0),
            json!(-1),
            json!("NaN"),
            json!("18446744073709551616"),
            Value::Null,
            json!(true),
        ] {
            assert!(
                recommended_fee_milli(&json!({"estimate":{"priorityBucket":{"feerate":rate}}}))
                    .is_err()
            );
        }
        assert!(recommended_fee_milli(&json!({})).is_err());
    }

    #[test]
    fn runtime_publishes_stake_proof_then_claims_with_preserved_receipt_once() -> Result<()> {
        use argent_runtime::TxContext;
        use kaspa_consensus_core::tx::{
            CovenantBinding, ScriptPublicKey, TransactionOutpoint, UtxoEntry,
        };
        let f = attested_fixture::Fixture::new().context("new fixture")?;
        let compiler = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/bin/silverc"));
        let config = Config::from_value(
            &json!({"network":"kaspa-mainnet","database":f.directory.path().join("runtime.sqlite3"),"max_fee_sompi":100000000,"wallet":f.wallet.path,"compiler":compiler}),
            f.directory.path(),
        )?;
        let mut manifest = crate::job_builder::make_manifest(
            &json!({"name":"runtime attestation", "query_at":now(),"sources":[{"url":"https://api.example.com/price","profile":"get-json/1","select":{"kind":"pointer","path":"/price"},"as":"json","stamp":null}]}),
            &f.key,
            now(),
            &"21".repeat(32),
        )?;
        manifest["time"] =
            json!({"start":now()-1,"end":now()+299,"step":300,"window":300,"deadline":300});
        let payment = PaymentState::new(
            f.network,
            hex::decode(crate::protocol::job_hash(&manifest)?)?
                .try_into()
                .unwrap(),
            f.node,
            (now() + 299) * 1000,
            governance::MAX_BUDGET,
            governance::REWARD,
        )?;
        let artifacts = governance::artifacts()?;
        let builder = artifacts.builder()?;
        let ordinary = ScriptPublicKey::new(0, hex::decode(format!("20{}ac", f.key))?.into());
        let mut context = TxContext::new().input(
            TransactionOutpoint::new("88".repeat(32).parse()?, 0),
            UtxoEntry::new(400 * governance::REWARD, ordinary, 500000000, false, None),
            vec![],
            0,
        );
        for (index, program) in Contracts::new(&compiler)
            .job_programs(&manifest)?
            .iter()
            .enumerate()
        {
            context = context.output(
                ScriptPublicKey::new(0, spk(program).into()),
                if index == 2 {
                    Some(CovenantBinding::new(0, TOKEN_ID.parse()?))
                } else {
                    None
                },
                governance::REWARD,
            );
        }
        context = context.actor_genesis_output(
            0,
            "launch::payment",
            governance::PAYMENT_ACTOR,
            payment.to_state()?,
            payment.value()?,
        );
        let genesis = builder.build_unsigned(&context)?;
        let id = genesis.id().to_string();
        let prepared_genesis =
            json!({"txid":id,"transaction":crate::wallet::native::rpc(&genesis)});
        let stake = attested_fixture::descriptor(&f.registered, attested_fixture::BIRTH);
        let mut entries: Vec<Value> = (0..4)
            .map(|i| attested_fixture::proof(&prepared_genesis, i, 500000001))
            .collect();
        entries.extend([
            stake["gate"].clone(),
            stake["token"].clone(),
            attested_fixture::funding(&f.key, 11),
            attested_fixture::funding(&f.key, 12),
        ]);
        let head = json!({"payment_id":id,"job_txid":id,"manifest":manifest,"state":payment,"utxo":attested_fixture::proof(&prepared_genesis,3,500000001),"paid_keys":[],"closed":false});
        let rpc = Arc::new(Fixture {
            entries: Mutex::new(entries),
            sends: Mutex::new(vec![]),
        });
        let chain = Chain::new(rpc.clone(), &compiler);
        let store = Store::open(&config.database, None)?;
        store.save_wallet_transaction(&f.registered, "submitted")?;
        store.mark_wallet_transaction(text(&f.registered["txid"])?, "confirmed")?;
        let anchor = "02".repeat(32);
        store.apply_scan(&json!({"cursor":anchor,"scan_anchors":[anchor],"accepted_txids":[id],"jobs":[{"job_id":id,"manifest":manifest,"discovered_txid":id,"discovered_anchor":anchor}],"reward_updates":[{"payment_id":id,"txid":id,"anchor":anchor,"previous":null,"next":head}]}))?;
        let rewards = Rewards::new(&config, false)?.unwrap();
        let cancellation = Cancellation::default();
        let publication = reconcile::Publication {
            repair_wallet: Some(rewards.wallet()),
            store: &store,
            chain: &chain,
            broadcast_allowed: true,
            fee_ceiling: config.max_fee_sompi,
            cancellation: &cancellation,
        };
        let task = PublicationTask {
            key: (id.clone(), 0),
            record: store.jobs()?.remove(0),
            value: json!({"collected_at":now(),"observations":[{"source_index":0,"status":"ok","value_json":"1.230000000000000000000e-8"}]}),
            cancellation: Cancellation::default(),
        };
        assert!(
            rewards
                .prepare_round(&publication, &task)
                .context("prepare answer")?
        );
        assert_eq!(store.reserved_inputs()?.len(), 3);
        rewards
            .prepare_next_claim(&publication)
            .context("prepare claim")?;
        assert!(
            rpc.sends.lock().unwrap().is_empty(),
            "cannot claim a receipt before answer acceptance"
        );
        publication
            .publish_round(&task.key, now())
            .context("publish answer")?;
        assert_eq!(rpc.sends.lock().unwrap().len(), 1);
        store.mark_confirmed(&id, 0)?;
        rewards
            .prepare_next_claim(&publication)
            .context("prepare claim")?;
        eprintln!(
            "runtime exact answer_fee_sompi={} claim_fee_sompi={}",
            store.get_report(&id, 0)?.unwrap()["payload"]["fee_sompi"],
            store
                .wallet_transactions(None)?
                .iter()
                .find(|r| r["payload"]["operation"] == "attested-claim")
                .map(|r| r["payload"]["fee_sompi"].clone())
                .unwrap_or_else(|| {
                    store.wallet_transactions(None).unwrap().last().unwrap()["payload"]["fee_sompi"]
                        .clone()
                })
        );
        let sends = rpc.sends.lock().unwrap().clone();
        assert_eq!(sends.len(), 2);
        let tx = &sends[1];
        assert_eq!(tx["inputs"].as_array().unwrap().len(), 5);
        assert_eq!(tx["outputs"][3]["amount"], governance::REWARD.to_string());
        assert_eq!(
            tx["outputs"][4]["amount"],
            crate::attested::RECEIPT_CARRIER.to_string()
        );
        assert_eq!(
            tx["payload"],
            store.get_report(&id, 0)?.unwrap()["payload"]["transaction"]["payload"]
        );
        let native: kaspa_consensus_core::tx::Transaction =
            crate::chain::rpc::to_native_transaction(tx)?.try_into()?;
        let updates = chain.reward_updates(&store,&[json!({"txid":native.id().to_string(),"accepting_block":"03".repeat(32),"transaction":tx})],&[])?;
        store.apply_scan(&json!({"cursor":"03".repeat(32),"scan_anchors":["03".repeat(32)],"accepted_txids":[native.id().to_string()],"reward_updates":updates}))?;
        assert_eq!(store.reward_claims()?[0]["status"], "paid");
        rewards
            .prepare_next_claim(&publication)
            .context("prepare claim")?;
        assert_eq!(rpc.sends.lock().unwrap().len(), 2);
        // Metadata survives pruning of completed report/wallet transaction rows.
        assert!(store.stake_descriptors()?.iter().any(|d| {
            d["birth_daa"]
                .as_str()
                .is_some_and(|s| s.parse::<u64>().ok() == Some(attested_fixture::BIRTH))
        }));
        Ok(())
    }
    include!("paid_scheduler_tests.rs");
}
