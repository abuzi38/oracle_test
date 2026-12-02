//! Own-wallet hints are never balances: direct consensus UTXOs prove every cell.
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
        let mut unique = vec![];
        for a in addresses {
            if !unique.contains(a) {
                unique.push(a.clone());
            }
        }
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
    pub fn touches_own(&self, _chain: &Chain, store: &Store, events: &[Value]) -> Result<bool> {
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
                let mut hint = json!({"outpoint":{"transactionId":txid,"index":index},"utxoEntry":{"amount":output["amount"],"blockDaaScore":"0","isCoinbase":false,"scriptPublicKey":output["scriptPublicKey"]},"asset":asset});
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
        Ok(
            json!({"upserts":upserts.into_values().collect::<Vec<_>>(),"spent":spent.iter().map(point_value).collect::<Vec<_>>(),"hints":hints,"local_effect":local_effect}),
        )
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
    /// Public indexer snapshots augment this command's token display only.
    /// Automatic funding continues to use the independently observed local cells.
    pub fn balance_with_indexers(
        &self,
        chain: &Chain,
        store: &Store,
        excluded: &BTreeSet<Point>,
    ) -> Result<Value> {
        self.balance_with_reader(chain, store, excluded, &super::token_index::PublicReader)
    }

    pub fn balance_with_reader(
        &self,
        chain: &Chain,
        store: &Store,
        excluded: &BTreeSet<Point>,
        reader: &dyn super::token_index::Reader,
    ) -> Result<Value> {
        use super::token_index::Source;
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
        snapshot: super::token_index::Snapshot,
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
            &json!({"token_id":TOKEN_ID,"decimals":8,"kas_atomic":kas.to_string(),"soluni504e_atomic":token.to_string(),"kas_basis":"current ordinary same-key KAS UTXOs","token_basis":"observed accepted DAG transfers, current UTXO scripts and covenant ID","token_history_complete":false,"outputs":outputs}),
        );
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
