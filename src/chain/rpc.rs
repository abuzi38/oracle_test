//! Official pinned Rust Kaspa gRPC client. JSON is an internal compatibility boundary.
#[path = "notifications.rs"]
mod notifications;
use anyhow::{Context, Result, bail, ensure};
use kaspa_grpc_client::GrpcClient;
use kaspa_rpc_core::{RpcTransaction, api::rpc::RpcApi};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
/// A definite response from this RPC peer, not proof of global invalidity.
#[derive(Debug, Clone)]
pub struct SubmissionRejected {
    pub txid: String,
    pub reason: String,
}
impl std::fmt::Display for SubmissionRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RPC rejected transaction {}: {}", self.txid, self.reason)
    }
}
impl std::error::Error for SubmissionRejected {}

pub trait Rpc: Send + Sync {
    fn call(&self, method: &str, request: &Value) -> Result<Value>;
    /// Capture before scanning. Events are hints and never advance a SQL cursor.
    fn chain_event_cursor(&self) -> Option<u64> {
        None
    }
    fn wait_for_chain_change(&self, _observed: u64, timeout: Duration) -> bool {
        std::thread::sleep(timeout);
        false
    }
}
pub struct DirectRpc {
    runtime: tokio::runtime::Runtime,
    client: Mutex<Option<GrpcClient>>,
    server: String,
    max_response_bytes: usize,
    events: Arc<notifications::Events>,
}
impl DirectRpc {
    pub fn new(server: &str) -> Result<Self> {
        Self::with_response_limit(server, 8 * 1024 * 1024)
    }
    pub fn with_response_limit(server: &str, max_response_bytes: usize) -> Result<Self> {
        ensure!(
            max_response_bytes > 0 && max_response_bytes <= isize::MAX as usize,
            "invalid RPC response budget"
        );
        ensure!(
            !server.contains('/') && !server.contains('@'),
            "RPC server must be host:port"
        );
        Ok(Self {
            runtime: tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?,
            client: Mutex::new(None),
            server: server.into(),
            max_response_bytes,
            events: Arc::new(notifications::Events::default()),
        })
    }
}
impl Rpc for DirectRpc {
    fn chain_event_cursor(&self) -> Option<u64> {
        self.events.start(&self.runtime, &self.server);
        Some(self.events.cursor())
    }
    fn wait_for_chain_change(&self, observed: u64, timeout: Duration) -> bool {
        self.events.wait(observed, timeout)
    }
    fn call(&self, method: &str, p: &Value) -> Result<Value> {
        let started = Instant::now();
        // Clone the multiplexed SDK client under a short lock. Holding this
        // mutex across a slow submission would stall independent discovery RPC.
        let cached = self
            .client
            .lock()
            .map_err(|_| anyhow::anyhow!("RPC client lock poisoned"))?
            .clone();
        let client = match cached {
            Some(client) => client,
            None => {
                let connected = self.runtime.block_on(async {
                    Ok::<_, anyhow::Error>(
                        tokio::time::timeout(
                            Duration::from_secs(30),
                            GrpcClient::connect(format!("grpc://{}", self.server)),
                        )
                        .await
                        .context("RPC connection timed out")??,
                    )
                })?;
                let mut slot = self
                    .client
                    .lock()
                    .map_err(|_| anyhow::anyhow!("RPC client lock poisoned"))?;
                slot.get_or_insert(connected).clone()
            }
        };
        let outcome = self.runtime.block_on(async {
            tokio::time::timeout(
                Duration::from_secs(30).saturating_sub(started.elapsed()),
                async {
                    let mut response = match method {
                        "getInfo" => serde_json::to_value(client.get_info().await?)?,
                        "getBlockDagInfo" => {
                            let dag = client.get_block_dag_info().await?;
                            let mut response = serde_json::to_value(&dag)?;
                            response["networkName"] = format!("kaspa-{}", dag.network).into();
                            response
                        }
                        "getSelectedTipHash" => {
                            json!({"selectedTipHash": client.get_sink().await?.sink})
                        }
                        "getVirtualChainFromBlock" => serde_json::to_value(
                            client
                                .get_virtual_chain_from_block(
                                    p["startHash"]
                                        .as_str()
                                        .context("start hash required")?
                                        .parse()?,
                                    p["includeAcceptedTransactionIds"].as_bool().unwrap_or(true),
                                    None,
                                )
                                .await?,
                        )?,
                        "getBlock" => json!({"block": client.get_block(
                        p["hash"].as_str().context("block hash required")?.parse()?,
                        p["includeTransactions"].as_bool().unwrap_or(true),
                    ).await?}),
                        "getUtxosByAddresses" => {
                            let addresses = p["addresses"]
                                .as_array()
                                .context("address list required")?
                                .iter()
                                .map(|value| {
                                    value
                                        .as_str()
                                        .context("address required")?
                                        .try_into()
                                        .map_err(anyhow::Error::from)
                                })
                                .collect::<Result<Vec<_>>>()?;
                            json!({"entries": client.get_utxos_by_addresses(addresses).await?})
                        }
                        "getFeeEstimate" => json!({"estimate": client.get_fee_estimate().await?}),
                        "getMempoolEntry" => {
                            // Presence is only a delivery hint. The gRPC wire flattens
                            // not-found and transport failures into errors; neither
                            // proves an input is free or an attempt can be replaced.
                            let transaction_id =
                                crate::config::hex32(&p["transactionId"])?.parse()?;
                            let entry = client
                                .get_mempool_entry(transaction_id, true, false)
                                .await?;
                            mempool_response(entry)
                        }
                        "submitTransaction" => {
                            let transaction = to_native_transaction(&p["transaction"])?;
                            let native: kaspa_consensus_core::tx::Transaction =
                                transaction.clone().try_into()?;
                            let expected = native.id().to_string();
                            let id = client
                                .submit_transaction(transaction, false)
                                .await
                                .map_err(|error| classify_submission_error(&expected, error))?;
                            json!({"transactionId":id})
                        }
                        _ => bail!("unsupported RPC method"),
                    };
                    normalize(&mut response)?;
                    ensure!(
                        serde_json::to_vec(&response)?.len() <= self.max_response_bytes,
                        "RPC response exceeds bound"
                    );
                    Ok::<_, anyhow::Error>(response)
                },
            )
            .await
            .context("RPC operation timed out")?
        });
        // A failed connection must not poison all later ticks. Never retry a
        // submission here: the durable outbox owns ambiguous send reconciliation.
        if outcome
            .as_ref()
            .is_err_and(|error| !expected_mempool_miss(method, p, error))
        {
            self.client
                .lock()
                .map_err(|_| anyhow::anyhow!("RPC client lock poisoned"))?
                .take();
        }
        outcome
    }
}

fn classify_submission_error(expected: &str, error: kaspa_rpc_core::RpcError) -> anyhow::Error {
    let reason = match &error {
        kaspa_rpc_core::RpcError::RejectedTransaction(id, reason) if id.to_string() == expected => {
            Some(reason.clone())
        }
        kaspa_rpc_core::RpcError::General(message) => message
            .strip_prefix(&format!("Rejected transaction {expected}: "))
            .filter(|reason| !reason.is_empty())
            .map(str::to_owned),
        _ => None,
    };
    match reason {
        Some(reason) => SubmissionRejected {
            txid: expected.to_owned(),
            reason: reason.chars().take(4096).collect(),
        }
        .into(),
        None => error.into(),
    }
}

// A normal lookup miss does not indicate a broken multiplexed connection. This
// classification affects connection reuse only: callers still receive the error
// and cannot treat it as proof that an attempt or its inputs are free.
fn expected_mempool_miss(method: &str, request: &Value, error: &anyhow::Error) -> bool {
    if method != "getMempoolEntry" {
        return false;
    }
    let Ok(id) = crate::config::hex32(&request["transactionId"]).and_then(|text| Ok(text.parse()?))
    else {
        return false;
    };
    let expected = kaspa_rpc_core::RpcError::TransactionNotFound(id).to_string();
    // The pinned gRPC conversion transports remote RpcError as its exact display
    // string; do not generalize this to substring matching or timeouts.
    error
        .downcast_ref::<kaspa_rpc_core::RpcError>()
        .is_some_and(|error| error.to_string() == expected)
}
fn mempool_response(entry: kaspa_rpc_core::RpcMempoolEntry) -> Value {
    json!({"mempoolEntry": {
        "fee": entry.fee.to_string(),
        "transaction": entry.transaction,
        "isOrphan": entry.is_orphan
    }})
}
pub fn shared(server: &str) -> Result<Arc<dyn Rpc>> {
    Ok(Arc::new(DirectRpc::new(server)?))
}
pub fn shared_with_response_limit(server: &str, max_response_bytes: usize) -> Result<Arc<dyn Rpc>> {
    Ok(Arc::new(DirectRpc::with_response_limit(
        server,
        max_response_bytes,
    )?))
}
fn normalize(v: &mut Value) -> Result<()> {
    match v {
        Value::Object(o) => {
            // The official Rust SDK calls transaction output amount `value`;
            // keep the existing durable/native-wallet JSON representation.
            if o.contains_key("scriptPublicKey") && o.contains_key("value") {
                let value = o.remove("value").unwrap();
                o.insert(
                    "amount".into(),
                    crate::config::uint(&value)?.to_string().into(),
                );
            }
            for (k, v) in o.iter_mut() {
                if k == "scriptPublicKey" && v.is_string() {
                    let bytes = hex::decode(v.as_str().unwrap())?;
                    ensure!(bytes.len() >= 2, "invalid script key");
                    *v = json!({"version":u16::from_be_bytes([bytes[0],bytes[1]]),"scriptPublicKey":hex::encode(&bytes[2..])});
                } else if [
                    "amount",
                    "blockDaaScore",
                    "sequence",
                    "lockTime",
                    "gas",
                    "mass",
                ]
                .contains(&k.as_str())
                    && v.is_number()
                {
                    *v = v.to_string().into();
                } else {
                    normalize(v)?;
                }
            }
        }
        Value::Array(a) => {
            for v in a {
                normalize(v)?
            }
        }
        _ => {}
    }
    Ok(())
}
pub fn to_native_transaction(v: &Value) -> Result<RpcTransaction> {
    let mut v = v.clone();
    for output in v["outputs"]
        .as_array_mut()
        .context("transaction outputs required")?
    {
        let object = output
            .as_object_mut()
            .context("transaction output required")?;
        let amount = object
            .remove("amount")
            .context("transaction output amount required")?;
        object.insert("value".into(), crate::config::uint(&amount)?.into());
    }
    fn convert(v: &mut Value) -> Result<()> {
        match v {
            Value::Object(o) => {
                for (k, v) in o.iter_mut() {
                    if k == "scriptPublicKey" && v.is_object() {
                        let version = v["version"].as_u64().context("script version required")?;
                        ensure!(version <= u16::MAX as u64, "script version too large");
                        *v = format!(
                            "{}{}",
                            hex::encode((version as u16).to_be_bytes()),
                            v["scriptPublicKey"]
                                .as_str()
                                .context("script bytes required")?
                        )
                        .into();
                    } else if [
                        "amount",
                        "blockDaaScore",
                        "sequence",
                        "lockTime",
                        "gas",
                        "mass",
                    ]
                    .contains(&k.as_str())
                        && v.is_string()
                    {
                        *v = crate::config::uint(v)?.into();
                    } else {
                        convert(v)?;
                    }
                }
            }
            Value::Array(a) => {
                for v in a {
                    convert(v)?
                }
            }
            _ => {}
        }
        Ok(())
    }
    convert(&mut v)?;
    Ok(serde_json::from_value(v)?)
}

// Regression support: exercise SDK serialization through the production
// normalization boundary without creating an RPC client or contacting a node.
#[cfg(test)]
pub(crate) fn normalize_sdk_fixture(response: &mut Value) -> Result<()> {
    normalize(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sdk_outputs_are_normalized_without_changing_utxo_amounts() {
        let mut value = json!({
        "block":{
        "transactions":[
        {
        "outputs":[
        {
        "value":1234,
        "scriptPublicKey":"010251"
        }
        ]
        }
        ]
        },
        "entries":[
        {
        "utxoEntry":{
        "amount":5678,
        "blockDaaScore":9,
        "scriptPublicKey":"000051"
        }
        }
        ]
        });
        normalize(&mut value).unwrap();
        assert_eq!(
            value["block"]["transactions"][0]["outputs"][0],
            json!({"amount":"1234","scriptPublicKey":{"version":258,"scriptPublicKey":"51"}})
        );
        assert_eq!(value["entries"][0]["utxoEntry"]["amount"], "5678");
        assert_eq!(value["entries"][0]["utxoEntry"]["blockDaaScore"], "9");
        assert!(value["entries"][0]["utxoEntry"].get("value").is_none());
    }

    #[test]
    fn mempool_transaction_roundtrip_retains_covenants_and_storage_mass() {
        use kaspa_consensus_core::{subnets::SUBNETWORK_ID_NATIVE, tx::*};
        let output = TransactionOutput::with_covenant(
            100_000_000,
            ScriptPublicKey::new(0, vec![0x51].into()),
            Some(CovenantBinding::new(0, TransactionId::from_bytes([7; 32]))),
        );
        let tx = Transaction::new_with_mass(
            1,
            vec![],
            vec![output],
            0,
            SUBNETWORK_ID_NATIVE,
            0,
            b"answer".to_vec(),
            1234,
        );
        let sdk: RpcTransaction = (&tx).into();
        let mut response = mempool_response(kaspa_rpc_core::RpcMempoolEntry::new(5678, sdk, true));
        normalize(&mut response).unwrap();
        let entry = &response["mempoolEntry"];
        assert_eq!(entry["fee"], "5678");
        assert_eq!(entry["isOrphan"], true);
        assert_eq!(entry["transaction"]["outputs"][0]["amount"], "100000000");
        let restored: Transaction = to_native_transaction(&entry["transaction"])
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(restored.id(), tx.id());
        assert_eq!(restored.storage_mass(), tx.storage_mass());
        assert_eq!(restored.outputs[0].covenant, tx.outputs[0].covenant);
        assert_eq!(restored.payload, tx.payload);
    }

    #[test]
    fn only_exact_lookup_miss_reuses_connection_and_error_remains_unknown() {
        let id = "07".repeat(32);
        let request = json!({"transactionId": id});
        let missing = kaspa_rpc_core::RpcError::TransactionNotFound(id.parse().unwrap());
        let typed = anyhow::Error::new(missing.clone());
        let wire = anyhow::Error::new(kaspa_rpc_core::RpcError::General(missing.to_string()));
        assert!(expected_mempool_miss("getMempoolEntry", &request, &typed));
        assert!(expected_mempool_miss("getMempoolEntry", &request, &wire));
        assert!(!expected_mempool_miss("submitTransaction", &request, &wire));
        assert!(!expected_mempool_miss(
            "getMempoolEntry",
            &json!({"transactionId":"08".repeat(32)}),
            &wire
        ));
        assert!(!expected_mempool_miss(
            "getMempoolEntry",
            &request,
            &anyhow::anyhow!("RPC request timeout")
        ));
        assert!(!expected_mempool_miss(
            "getMempoolEntry",
            &request,
            &anyhow::anyhow!(missing.to_string())
        ));
    }
    #[test]
    fn only_typed_exact_transaction_peer_rejections_are_definitive() {
        let id = "11".repeat(32);
        let typed = kaspa_rpc_core::RpcError::RejectedTransaction(
            id.parse().unwrap(),
            "insufficient fee".into(),
        );
        assert!(classify_submission_error(&id, typed.clone()).is::<SubmissionRejected>());
        let wire = kaspa_rpc_core::RpcError::General(typed.to_string());
        assert!(classify_submission_error(&id, wire).is::<SubmissionRejected>());
        assert!(!classify_submission_error(&"22".repeat(32), typed).is::<SubmissionRejected>());
        for message in [
            format!("RPC request timeout: Rejected transaction {id}: insufficient fee"),
            format!("Rejected transaction {id}: "),
            "RPC operation timed out".into(),
        ] {
            assert!(
                !classify_submission_error(&id, kaspa_rpc_core::RpcError::General(message))
                    .is::<SubmissionRejected>()
            );
        }
    }
}
