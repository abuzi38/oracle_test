//! Own-wallet hints are never balances: direct consensus UTXOs prove every cell.
mod balance;
mod scanning;
use super::Wallet;
use crate::{
    chain::{
        Chain,
        contracts::{TOKEN_ID, address, spk, token_program},
    },
    config::{hex32, uint},
    protocol,
    storage::Store,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
type Point = (String, i64);
#[derive(Debug, Clone, PartialEq)]
struct Identity {
    asset: String,
    amount: Option<String>,
    script: Value,
    covenant: Value,
    extra: Value,
}
#[derive(Clone)]
pub struct WalletState {
    pub identity: Value,
    pub node_key: String,
    pub address: String,
}
fn point(row: &Value) -> Result<Point> {
    let p = &row["outpoint"];
    let id = hex32(&p["transactionId"])?;
    let i = uint(&p["index"])?;
    ensure!(i <= u32::MAX as u64, "wallet output index differs");
    Ok((id.to_owned(), i as i64))
}
fn point_value(p: &Point) -> Value {
    json!({"transactionId":p.0,"index":p.1})
}
fn ordinary(key: &str) -> Value {
    json!({"version":0,"scriptPublicKey":format!("20{key}ac")})
}
fn rows(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}
/// Decode only bounded push opcodes and ScriptNum small-integer encodings.
pub fn pushes(script: &[u8]) -> Result<Vec<Vec<u8>>> {
    ensure!(script.len() <= 65536, "witness too large");
    let mut out = vec![];
    let mut offset = 0;
    while offset < script.len() {
        let op = script[offset];
        offset += 1;
        let size = match op {
            0..=75 => op as usize,
            76..=78 => {
                let width = match op {
                    76 => 1,
                    77 => 2,
                    _ => 4,
                };
                ensure!(offset + width <= script.len(), "truncated push length");
                let mut bytes = [0; 4];
                bytes[..width].copy_from_slice(&script[offset..offset + width]);
                offset += width;
                u32::from_le_bytes(bytes) as usize
            }
            79 => {
                out.push(vec![0x81]);
                ensure!(out.len() <= 32, "too many witness arguments");
                continue;
            }
            81..=96 => {
                out.push(vec![op - 80]);
                ensure!(out.len() <= 32, "too many witness arguments");
                continue;
            }
            _ => anyhow::bail!("non-push token witness"),
        };
        ensure!(
            size <= 65536 && offset + size <= script.len(),
            "truncated push data"
        );
        out.push(script[offset..offset + size].to_vec());
        offset += size;
        ensure!(out.len() <= 32, "too many witness arguments");
    }
    Ok(out)
}
/// ABI-derived owned token amounts; callers still authenticate current live cells.
pub fn token_hints(transaction: &Value, node_key: &str) -> Result<Vec<(usize, String)>> {
    hex32(&json!(node_key))?;
    let key = hex::decode(node_key)?;
    let baseline = token_program(1, &[0; 32], 0)?;
    let mut amounts = BTreeSet::new();
    for input in rows(&transaction["inputs"]) {
        let Some(script) = input["signatureScript"]
            .as_str()
            .filter(|s| (8062..=131072).contains(&s.len()))
        else {
            continue;
        };
        let parsed = (|| -> Result<Vec<i64>> {
            let args = pushes(&hex::decode(script)?)?;
            ensure!(
                args.len() == 9 && args[7] == [0x79, 0xc7, 0x1c, 0x23],
                "unrecognized token entry"
            );
            let redeem = &args[8];
            ensure!(
                redeem.len() == baseline.len()
                    && redeem[..1] == baseline[..1]
                    && redeem[1..34] == baseline[1..34]
                    && redeem[146..] == baseline[146..],
                "token template differs"
            );
            let count = args[0].len() / 8;
            ensure!((1..=3).contains(&count), "token column count");
            ensure!(
                args[..6].iter().map(Vec::len).eq([
                    8 * count,
                    32 * count,
                    count,
                    count,
                    32 * count,
                    32 * count
                ]),
                "token column widths"
            );
            let mut found = vec![];
            for i in 0..count {
                let amount = i64::from_le_bytes(args[0][i * 8..(i + 1) * 8].try_into()?);
                if amount > 0
                    && args[1][32 * i..32 * (i + 1)] == key
                    && args[2][i] == 0
                    && args[3][i] == 0
                    && args[4][32 * i..32 * (i + 1)] == [0; 32]
                    && args[5][32 * i..32 * (i + 1)] == [0; 32]
                {
                    found.push(amount);
                }
            }
            Ok(found)
        })();
        if let Ok(found) = parsed {
            amounts.extend(found);
        }
    }
    let mut hints = vec![];
    for amount in amounts {
        let expected = json!({"version":0,"scriptPublicKey":hex::encode(spk(&token_program(amount as u64,&key,0)?))});
        for (index, output) in rows(&transaction["outputs"]).iter().enumerate() {
            if output["scriptPublicKey"] == expected {
                hints.push((index, amount.to_string()));
            }
        }
    }
    Ok(hints)
}
/// Ordinary KAS funds are the only native fee-funding address.
pub fn funding_addresses(_cells: &[Value], ordinary_address: &str) -> Result<Vec<String>> {
    Ok(vec![ordinary_address.to_owned()])
}
impl WalletState {
    pub fn new(wallet: &Wallet) -> Result<Self> {
        Self::from_identity(wallet.info()?)
    }
    pub fn from_identity(identity: Value) -> Result<Self> {
        ensure!(
            identity["network"] == "kaspa-mainnet",
            "wallet network differs"
        );
        let node_key = hex32(&identity["node_key"])?.to_owned();
        let address = identity["address"]
            .as_str()
            .context("wallet address missing")?
            .to_owned();
        Ok(Self {
            identity,
            node_key,
            address,
        })
    }
    fn check_chain(&self, chain: &Chain) -> Result<()> {
        ensure!(
            self.identity["network"] == chain.network && chain.network == "kaspa-mainnet",
            "wallet network differs"
        );
        Ok(())
    }
    fn identity_for(&self, _chain: &Chain, hint: &Value) -> Result<Identity> {
        if hint["asset"] == "soluni504e" {
            let amount = protocol::money(&hint["amount_raw"])?;
            ensure!(amount > 0, "positive wallet token amount required");
            return Ok(Identity {
                asset: "soluni504e".into(),
                amount: Some(amount.to_string()),
                script: json!({"version":0,"scriptPublicKey":hex::encode(spk(&token_program(amount,&hex::decode(&self.node_key)?,0)?))}),
                covenant: json!(TOKEN_ID),
                extra: json!({}),
            });
        }
        ensure!(hint["asset"] == "kas", "unsupported wallet asset");
        ensure!(
            hint["utxoEntry"]["covenantId"].is_null(),
            "ordinary wallet covenant differs"
        );
        Ok(Identity {
            asset: "kas".into(),
            amount: None,
            script: ordinary(&self.node_key),
            covenant: Value::Null,
            extra: json!({}),
        })
    }
    fn live(&self, chain: &Chain, addresses: &[String]) -> Result<Vec<Value>> {
        let mut result = vec![];
        let unique = addresses
            .iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        for batch in unique.chunks(64) {
            let response = chain
                .rpc
                .call("getUtxosByAddresses", &json!({"addresses":batch}))?;
            let entries = response["entries"]
                .as_array()
                .context("invalid wallet UTXO response")?;
            ensure!(entries.len() <= 10000, "invalid wallet UTXO response");
            result.extend(entries.iter().cloned());
        }
        Ok(result)
    }
}
fn merge(target: &mut Value, extra: &Value) {
    if let (Some(target), Some(extra)) = (target.as_object_mut(), extra.as_object()) {
        target.extend(extra.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
}
fn matches_identity(entry: &Value, identity: &Identity) -> bool {
    entry["isCoinbase"] == false
        && entry["scriptPublicKey"] == identity.script
        && entry["covenantId"] == identity.covenant
}
fn restored(row: &Value, identity: &Identity) -> Value {
    let mut value =
        json!({"outpoint":row["outpoint"],"utxoEntry":row["utxoEntry"],"asset":identity.asset});
    merge(&mut value, &identity.extra);
    if let Some(amount) = &identity.amount {
        value["amount_raw"] = json!(amount);
    }
    value
}
