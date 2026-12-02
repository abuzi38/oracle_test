// Offline Mainnet transaction builder. No RPC and no broadcast.
// Private keys are read only from an explicitly configured owner-only file.
use argent_artifact::Artifact;
use argent_runtime::{ArtifactBundle, EntryCall, TxBuilder, TxContext, args, state};
use kaspa_consensus_core::{
    config::params::MAINNET_PARAMS,
    hashing::{
        sighash::{SigHashReusedValuesUnsync, calc_schnorr_signature_hash},
        sighash_type::SIG_HASH_ALL,
    },
    mass::{ComputeBudget, Mass, MassCalculator},
    tx::{
        CovenantBinding, PopulatedTransaction, ScriptPublicKey, Transaction, TransactionOutpoint,
        UtxoEntry,
    },
};
use kaspa_txscript::script_builder::ScriptBuilder;
use secp256k1::{Keypair, Message, SECP256K1};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};
use zeroize::Zeroizing;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const ART: &[u8] = include_bytes!("../../contracts/vendor/kcc20/upstream-token-artifact.json");
const TOKEN: &str = "bc25bca8b5a69315aac8513a8d44cf61fb8a91fe6b87d20be718e38fed42039e";
fn txt(v: &Value) -> Result<&str> {
    v.as_str().ok_or("string required".into())
}
fn uint(v: &Value) -> Result<u64> {
    let s = txt(v)?;
    if s.is_empty() || (s.len() > 1 && s.starts_with('0')) || !s.bytes().all(|x| x.is_ascii_digit())
    {
        return Err("canonical unsigned integer string required".into());
    }
    Ok(s.parse()?)
}
fn bytes(v: &Value) -> Result<Vec<u8>> {
    Ok(hex::decode(txt(v)?)?)
}
pub(crate) fn p2pk(k: &[u8]) -> ScriptPublicKey {
    let mut s = vec![32];
    s.extend(k);
    s.push(0xac);
    ScriptPublicKey::new(0, s.into())
}
fn st(n: i64, k: &[u8], scheme: u8) -> BTreeMap<String, argent_runtime::ArtifactValue> {
    state! {amount:n,owner:k.to_vec(),owner_scheme:scheme,borrow_scheme:0u8,borrow_guard:vec![0u8;32],extension_commitment:vec![0u8;32]}
}
struct LocalKey(Keypair);
impl Drop for LocalKey {
    fn drop(&mut self) {
        self.0.non_secure_erase();
    }
}
fn read_key(path: &str, credential: bool) -> Result<Keypair> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let meta = file.metadata()?;
    let owner = unsafe { libc::geteuid() };
    let permitted = if credential {
        (meta.uid() == owner || meta.uid() == 0) && meta.mode() & 0o137 == 0
    } else {
        meta.uid() == owner && meta.mode() & 0o077 == 0
    };
    if !meta.is_file() || !permitted || meta.len() > 4096 {
        return Err("wallet must be a small protected regular file".into());
    }
    let mut raw = Zeroizing::new(Vec::new());
    file.take(4097).read_to_end(&mut raw)?;
    if raw.len() > 4096 {
        return Err("wallet too large".into());
    }
    fn secret_text<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Zeroizing<String>, D::Error> {
        <String as serde::Deserialize>::deserialize(deserializer).map(Zeroizing::new)
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SecretWallet {
        network: String,
        #[serde(deserialize_with = "secret_text")]
        private_key: Zeroizing<String>,
    }
    let value: SecretWallet = serde_json::from_slice(&raw)?;
    if value.network != "kaspa-mainnet" {
        return Err("wallet network mismatch".into());
    }
    let key = Zeroizing::new(hex::decode(value.private_key.as_str())?);
    Ok(Keypair::from_seckey_slice(SECP256K1, &key)?)
}
/// Signer-only reader: systemd credentials may be root-owned and group-readable.
/// Legacy worker reads retain their stricter current-owner-only requirement.
pub(crate) fn load_key(path: &std::path::Path) -> anyhow::Result<Keypair> {
    let path = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("credential path must be UTF-8"))?;
    read_key(path, true).map_err(|_| anyhow::anyhow!("signer credential rejected"))
}
fn wallet(path: &str) -> Result<Keypair> {
    read_key(path, false)
}

fn identity(k: &Keypair) -> Value {
    let pk = k.x_only_public_key().0.serialize();
    json!({"node_key":hex::encode(pk),"address":kaspa_addresses::Address::new(kaspa_addresses::Prefix::Mainnet,kaspa_addresses::Version::PubKey,&pk).to_string(),"network":"kaspa-mainnet"})
}
pub(crate) fn entry(v: &Value) -> Result<(TransactionOutpoint, UtxoEntry)> {
    let o = &v["outpoint"];
    let u = &v["utxoEntry"];
    let index = o["index"]
        .as_u64()
        .filter(|n| *n <= u32::MAX as u64)
        .ok_or("invalid output index")? as u32;
    if u["isCoinbase"] != false || u["scriptPublicKey"]["version"] != 0 {
        return Err("unsupported UTXO".into());
    }
    let cid = if u["covenantId"].is_null() {
        None
    } else {
        Some(txt(&u["covenantId"])?.parse()?)
    };
    Ok((
        TransactionOutpoint::new(txt(&o["transactionId"])?.parse()?, index),
        UtxoEntry::new(
            uint(&u["amount"])?,
            ScriptPublicKey::new(0, bytes(&u["scriptPublicKey"]["scriptPublicKey"])?.into()),
            uint(&u["blockDaaScore"])?,
            false,
            cid,
        ),
    ))
}
pub(crate) fn mass(tx: &mut Transaction, entries: &[UtxoEntry]) -> Result<u64> {
    let c = MassCalculator::new_with_consensus_params(&MAINNET_PARAMS);
    let n = c.calc_non_contextual_masses(tx);
    let p = PopulatedTransaction::new(tx, entries.to_vec());
    let x = c.calc_contextual_masses(&p).ok_or("invalid storage mass")?;
    let m = Mass::new(n, x).normalized_max(&MAINNET_PARAMS.mempool_block_mass_cofactors().after());
    if m > MAINNET_PARAMS
        .mempool_block_mass_limits()
        .after()
        .reference()
    {
        return Err("mainnet mass limit exceeded".into());
    }
    tx.set_storage_mass(x.storage_mass);
    tx.finalize();
    Ok(m)
}
// RPC relay policy prices only non-contextual resource usage. Storage mass
// still affects the chosen inclusion-rate fee, but must not multiply the relay
// minimum: doing so needlessly overprices storage-heavy token transactions.
const MINIMUM_RELAY_FEE_RATE_MILLI: u64 = 100_000;
pub(crate) struct FeePolicy {
    inclusion_rate_milli: u64,
    relay_rate_milli: u64,
}
impl FeePolicy {
    pub(crate) fn from_request(request: &Value) -> Result<Self> {
        let inclusion_rate_milli = uint(&request["fee_rate_milli"])?;
        let relay_rate_milli = if request["minimum_relay_fee_rate_milli"].is_null() {
            MINIMUM_RELAY_FEE_RATE_MILLI
        } else {
            uint(&request["minimum_relay_fee_rate_milli"])?
        };
        if inclusion_rate_milli == 0 || relay_rate_milli == 0 {
            return Err("positive inclusion and relay fee rates required".into());
        }
        Ok(Self {
            inclusion_rate_milli,
            relay_rate_milli,
        })
    }
    pub(crate) fn required(&self, total_mass: u64, tx: &Transaction) -> Result<u64> {
        let inclusion = total_mass
            .checked_mul(self.inclusion_rate_milli)
            .ok_or("fee overflow")?
            .div_ceil(1000);
        Ok(inclusion
            .max(relay_fee(relay_mass(tx), self.relay_rate_milli)?)
            .max(10_000))
    }
}
fn relay_mass(tx: &Transaction) -> u64 {
    MassCalculator::new_with_consensus_params(&MAINNET_PARAMS)
        .calc_non_contextual_masses(tx)
        .normalized_max(&MAINNET_PARAMS.mempool_block_mass_cofactors().raw_post())
}
fn relay_fee(mass: u64, rate_milli: u64) -> Result<u64> {
    if rate_milli == 0 {
        return Err("positive relay fee rate required".into());
    }
    // Match pinned mempool standardness exactly, including its tiny-mass case.
    let fee = mass.checked_mul(rate_milli).ok_or("relay fee overflow")? / 1000;
    Ok(if fee == 0 { rate_milli } else { fee }.min(kaspa_consensus_core::constants::MAX_SOMPI))
}

pub(crate) fn rpc(tx: &Transaction) -> Value {
    json!({"version":tx.version,"inputs":tx.inputs.iter().map(|i|json!({"previousOutpoint":{"transactionId":i.previous_outpoint.transaction_id.to_string(),"index":i.previous_outpoint.index},"signatureScript":hex::encode(&i.signature_script),"sequence":i.sequence.to_string(),"sigOpCount":0,"computeBudget":i.compute_commit.compute_budget().unwrap_or_default()})).collect::<Vec<_>>(),"outputs":tx.outputs.iter().map(|o|{let mut v=json!({"amount":o.value.to_string(),"scriptPublicKey":{"version":o.script_public_key.version(),"scriptPublicKey":hex::encode(o.script_public_key.script())}});if let Some(b)=o.covenant{v["covenant"]=json!({"authorizingInput":b.authorizing_input,"covenantId":b.covenant_id.to_string()})}v}).collect::<Vec<_>>(),"lockTime":tx.lock_time.to_string(),"subnetworkId":tx.subnetwork_id.to_string(),"gas":tx.gas.to_string(),"payload":hex::encode(&tx.payload),"mass":tx.storage_mass().to_string()})
}
/// Revalidate frozen transactions using only their public UTXO proofs.
/// This does not establish that the UTXOs are still live; RPC proves that separately.
pub(super) fn verify_prepared(prepared: &Value) -> Result<()> {
    let wire = crate::chain::rpc::to_native_transaction(&prepared["transaction"])
        .map_err(|_| "invalid frozen transaction")?;
    let tx: Transaction = wire
        .try_into()
        .map_err(|_| "invalid frozen consensus transaction")?;
    if tx.id().to_string() != txt(&prepared["txid"])? {
        return Err("frozen transaction ID differs".into());
    }
    let proofs = prepared["input_utxos"]
        .as_array()
        .ok_or("public input proofs required")?;
    if proofs.is_empty() || proofs.len() != tx.inputs.len() {
        return Err("public input count differs".into());
    }
    let mut entries = Vec::with_capacity(proofs.len());
    let mut total = 0u64;
    let mut seen = BTreeSet::new();
    for (input, proof) in tx.inputs.iter().zip(proofs) {
        let (point, utxo) = entry(proof)?;
        if point != input.previous_outpoint || !seen.insert((point.transaction_id, point.index)) {
            return Err("frozen input identity differs or duplicated".into());
        }
        total = total
            .checked_add(utxo.amount)
            .ok_or("frozen input amount overflow")?;
        entries.push(utxo);
    }
    let outputs = tx.outputs.iter().try_fold(0u64, |sum, o| {
        sum.checked_add(o.value)
            .ok_or("frozen output amount overflow")
    })?;
    let fee = total
        .checked_sub(outputs)
        .ok_or("frozen transaction overspends")?;
    if fee != uint(&prepared["fee_sompi"])? {
        return Err("frozen fee differs".into());
    }
    let mut measured = tx.clone();
    let actual_mass = mass(&mut measured, &entries)?;
    if measured.storage_mass() != tx.storage_mass()
        || actual_mass != prepared["mass"].as_u64().ok_or("frozen mass required")?
    {
        return Err("frozen mass differs".into());
    }
    let mut executed = tx.clone();
    argent_runtime::execute_transaction_with_covenants(&mut executed, entries)?;
    for (signed, executed) in tx.inputs.iter().zip(&executed.inputs) {
        if signed.compute_commit.compute_budget().unwrap_or_default()
            < executed.compute_commit.compute_budget().unwrap_or_default()
        {
            return Err("frozen compute budget exceeded".into());
        }
    }
    Ok(())
}
/// Public-only fee diagnostics for a frozen transaction; never opens a wallet.
pub(super) fn prepared_fee_requirements(prepared: &Value, relay_rate_milli: u64) -> Result<Value> {
    verify_prepared(prepared)?;
    let wire = crate::chain::rpc::to_native_transaction(&prepared["transaction"])
        .map_err(|_| "invalid frozen transaction")?;
    let tx: Transaction = wire
        .try_into()
        .map_err(|_| "invalid frozen consensus transaction")?;
    let relay_mass = relay_mass(&tx);
    Ok(json!({
        "mass": prepared["mass"], "relay_mass": relay_mass,
        "minimum_relay_fee_rate_milli": relay_rate_milli.to_string(),
        "minimum_relay_fee_sompi": relay_fee(relay_mass, relay_rate_milli)?.to_string(),
        "fee_sompi": prepared["fee_sompi"]
    }))
}
pub(super) fn run(r: &Value, path: &str) -> Result<Value> {
    if r["operation"] == "init" {
        let mut raw = Zeroizing::new([0u8; 32]);
        fs::File::open("/dev/urandom")?.read_exact(raw.as_mut())?;
        let k = LocalKey(Keypair::from_seckey_slice(SECP256K1, raw.as_ref())?);
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        let encoded = Zeroizing::new(hex::encode(raw.as_ref()));
        let serialized = Zeroizing::new(format!(
            r#"{{"network":"kaspa-mainnet","private_key":"{}"}}"#,
            encoded.as_str()
        ));
        f.write_all(serialized.as_bytes())?;
        f.sync_all()?;
        let parent = std::path::Path::new(path)
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(std::path::Path::new("."));
        fs::File::open(parent)?.sync_all()?;
        return Ok(identity(&k.0));
    }
    let k = LocalKey(wallet(path)?);
    run_with_key(r, &k.0)
}

/// The managed signer receives a fixed already-unlocked key. No key creation,
/// file-path selection, or unrestricted digest signing is exposed here.
pub(crate) fn run_with_key(r: &Value, k: &Keypair) -> Result<Value> {
    match txt(&r["operation"])? {
        "info" => Ok(identity(k)),
        "send-kas" | "send-token" => transfer::send(r, k),
        "stake-v5-register"
        | "stake-v5-topup"
        | "stake-v5-withdraw-partial"
        | "stake-v5-withdraw"
        | "stake-v5-reclaim" => crate::stake_v5::builder::build(txt(&r["operation"])?, r, k)
            .map(|mut p| {
                p["stake_operation"] = r["operation"].clone();
                p["stake_amount_raw"] = r["amount_raw"].clone();
                p["stake_request"] = r.clone();
                if r["operation"] == "stake-v5-reclaim" {
                    p["receipt_reclaim"] = json!(format!(
                        "{}:{}",
                        txt(&r["receipt"]["utxo"]["outpoint"]["transactionId"])
                            .unwrap_or("invalid"),
                        r["receipt"]["utxo"]["outpoint"]["index"]
                    ));
                }
                p
            })
            .map_err(|e| {
                if e.downcast_ref::<crate::wallet::InsufficientFunding>()
                    .is_some()
                {
                    Box::new(crate::wallet::InsufficientFunding) as Box<dyn std::error::Error>
                } else {
                    e.to_string().into()
                }
            }),
        "attested-register" | "attested-answer" | "attested-claim" | "attested-withdraw"
        | "attested-reclaim" => crate::attested::builder::build(txt(&r["operation"])?, r, k)
            .map_err(|e| {
                if e.downcast_ref::<crate::wallet::InsufficientFunding>()
                    .is_some()
                {
                    Box::new(crate::wallet::InsufficientFunding) as Box<dyn std::error::Error>
                } else {
                    e.to_string().into()
                }
            }),
        "job-create" | "job-refund" => job_builder::build(r, k),
        "fifty-admit" | "fifty-receipt" | "fifty-activate" => fifty::build(r, k),
        _ => Err("unsupported wallet operation".into()),
    }
}

#[path = "native/fifty.rs"]
pub(crate) mod fifty;
#[path = "native/job_builder.rs"]
mod job_builder;
#[path = "native/transfer.rs"]
mod transfer;

#[cfg(test)]
#[path = "native/fee_tests.rs"]
mod fee_tests;
