//! Token indexers supply discovery hints. Only live local consensus UTXOs are spendable.
use anyhow::{Context, Result, ensure};
use oracle_node::{
    chain::{
        Chain,
        contracts::{TOKEN_ID, address, spk, token_program},
        rpc::Rpc,
    },
    wallet::token_index::{PublicReader, Reader, Snapshot, Source},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
};

const MAX_CELLS: usize = 20_000;

/// A locally verified lower bound. A stateless signer cannot prove that a public
/// indexer omitted no token cells at other covenant addresses.
pub struct TokenDiscovery {
    pub verified_balance_raw: u128,
    pub cells: Vec<Value>,
    pub source: Source,
    pub history_complete: bool,
}

pub fn discover(rpc: Arc<dyn Rpc>, owner: &str) -> Result<TokenDiscovery> {
    discover_with_reader(rpc, owner, &PublicReader)
}

pub fn discover_with_reader(
    rpc: Arc<dyn Rpc>,
    owner: &str,
    reader: &dyn Reader,
) -> Result<TokenDiscovery> {
    ensure!(
        owner.len() == 64
            && owner
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "canonical wallet key required"
    );
    let owner_bytes = hex::decode(owner)?;
    let chain = Chain::new(rpc, Path::new("/dev/null"));
    let dag = chain.state()?;
    let mut last_error = None;
    for source in [Source::Kasvio, Source::Kascov] {
        match reader
            .read(source, owner, &dag)
            .and_then(|snapshot| verify(&chain, &owner_bytes, snapshot, source))
        {
            Ok(found) => return Ok(found),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.context("no public token snapshot passed local UTXO verification")?)
}

fn amount(value: &Value) -> Result<u64> {
    let text = value.as_str().context("token amount must be text")?;
    ensure!(
        !text.is_empty()
            && (text == "0" || !text.starts_with('0'))
            && text.bytes().all(|b| b.is_ascii_digit()),
        "noncanonical token amount"
    );
    let value: u64 = text.parse()?;
    ensure!(
        value > 0 && value <= i64::MAX as u64,
        "unsupported token amount"
    );
    Ok(value)
}

fn carrier(value: &Value) -> Result<u64> {
    let text = value.as_str().context("carrier amount must be text")?;
    ensure!(
        !text.is_empty()
            && (text == "0" || !text.starts_with('0'))
            && text.bytes().all(|b| b.is_ascii_digit()),
        "noncanonical carrier amount"
    );
    let value: u64 = text.parse()?;
    ensure!(value > 0, "token carrier must be positive");
    Ok(value)
}

fn point(value: &Value) -> Result<(String, u32)> {
    let txid = value["outpoint"]["transactionId"]
        .as_str()
        .context("missing token transaction ID")?;
    ensure!(
        txid.len() == 64
            && txid
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "noncanonical token transaction ID"
    );
    let index = value["outpoint"]["index"]
        .as_u64()
        .context("missing token output index")?;
    Ok((txid.to_owned(), u32::try_from(index)?))
}

fn verify(
    chain: &Chain,
    owner: &[u8],
    snapshot: Snapshot,
    source: Source,
) -> Result<TokenDiscovery> {
    ensure!(
        snapshot.cells.len() <= MAX_CELLS,
        "token snapshot too large"
    );
    let mut expected = BTreeMap::new();
    let mut addresses = BTreeSet::new();
    let mut scripts = BTreeSet::new();
    let mut total = 0u128;
    for candidate in snapshot.cells {
        let tokens = amount(&candidate["amount_raw"])?;
        let script_hex = hex::encode(spk(&token_program(tokens, owner, 0)?));
        let script = json!({"version":0,"scriptPublicKey":script_hex});
        let claim = &candidate["utxoEntry"];
        ensure!(
            candidate["asset"] == "soluni504e"
                && claim["scriptPublicKey"] == script
                && claim["covenantId"] == TOKEN_ID
                && claim["isCoinbase"] == false,
            "token candidate does not match pinned wallet covenant"
        );
        if !claim["amount"].is_null() {
            carrier(&claim["amount"])?;
        }
        addresses.insert(address(&hex::decode(&script_hex)?)?);
        scripts.insert(script_hex);
        total = total
            .checked_add(tokens as u128)
            .context("token total overflow")?;
        ensure!(
            expected.insert(point(&candidate)?, candidate).is_none(),
            "duplicate token candidate"
        );
    }
    ensure!(
        total == snapshot.total,
        "token snapshot total differs from its cells"
    );

    let mut live = BTreeMap::new();
    let addresses: Vec<_> = addresses.into_iter().collect();
    for batch in addresses.chunks(64) {
        let response = chain
            .rpc
            .call("getUtxosByAddresses", &json!({"addresses":batch}))?;
        let entries = response["entries"]
            .as_array()
            .context("invalid local UTXO response")?;
        ensure!(entries.len() <= 10_000, "local UTXO response too large");
        for row in entries {
            let script = row["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"].as_str();
            if script.is_some_and(|s| scripts.contains(s)) {
                ensure!(
                    live.insert(point(row)?, row.clone()).is_none(),
                    "duplicate local token output"
                );
            }
        }
    }
    ensure!(
        live.len() == expected.len(),
        "public token snapshot omits or invents a local output"
    );
    let mut cells = Vec::with_capacity(expected.len());
    for (point, candidate) in expected {
        let local = live
            .remove(&point)
            .context("public token candidate is spent or unavailable")?;
        let actual = &local["utxoEntry"];
        let claimed = &candidate["utxoEntry"];
        ensure!(
            actual["scriptPublicKey"] == claimed["scriptPublicKey"]
                && actual["covenantId"] == TOKEN_ID
                && actual["isCoinbase"] == false,
            "local token profile differs"
        );
        let local_carrier = carrier(&actual["amount"])?;
        if !claimed["amount"].is_null() {
            ensure!(
                carrier(&claimed["amount"])? == local_carrier,
                "token carrier claim differs from local node"
            );
        }
        cells.push(json!({"asset":"soluni504e", "amount_raw":candidate["amount_raw"], "outpoint":local["outpoint"], "utxoEntry":actual}));
    }
    Ok(TokenDiscovery {
        verified_balance_raw: total,
        cells,
        source,
        history_complete: false,
    })
}
