//! Public token indexers discover candidates, never spendable wallet inputs.
//! Callers must bind the complete single-source snapshot to live consensus UTXOs.
use crate::{
    chain::contracts::{TEMPLATE, TOKEN_ID, spk, token_program},
    protocol,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX_BYTES: usize = 1024 * 1024;
const MAX_ROWS: usize = 20_000;
const ZERO: &str = "0000000000000000000000000000000000000000000000000000000000000000";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Kasvio,
    Kascov,
}
impl Source {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Kasvio => "kasvio",
            Self::Kascov => "kascov",
        }
    }
}
pub struct Snapshot {
    pub total: u128,
    pub cells: Vec<Value>,
}
pub trait Reader {
    fn read(&self, source: Source, owner: &str, dag: &Value) -> Result<Snapshot>;
}
pub struct PublicReader;
impl Reader for PublicReader {
    fn read(&self, source: Source, owner: &str, dag: &Value) -> Result<Snapshot> {
        hex32(owner)?;
        ensure!(
            dag["networkName"] == "kaspa-mainnet",
            "token discovery requires mainnet"
        );
        let budget = match source {
            Source::Kasvio => Duration::from_millis(2500),
            Source::Kascov => Duration::from_secs(7),
        };
        let deadline = Instant::now() + budget;
        let client = reqwest::blocking::Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_millis(2500))
            .user_agent("Mozilla/5.0 (compatible; OracleNode/2.0)")
            .build()?;
        let snapshot = match source {
            Source::Kasvio => {
                let url = format!(
                    "https://kasvio.network/api/kcc20/v4/tokens/{TOKEN_ID}/balance?owner={owner}&scheme=00"
                );
                primary(&get(&client, &url, deadline)?, owner, current_ms()?)?
            }
            Source::Kascov => {
                let base = format!("https://kascov.io/data/mainnet/token/{TOKEN_ID}");
                let summary = get(&client, &base, deadline)?;
                let cells = get(&client, &format!("{base}/cells?limit=20000"), deadline)?;
                fallback(&summary, &cells, owner, dag, current_ms()?)?
            }
        };
        ensure!(
            Instant::now() <= deadline,
            "token discovery deadline exceeded"
        );
        Ok(snapshot)
    }
}
fn get(client: &reqwest::blocking::Client, url: &str, deadline: Instant) -> Result<Value> {
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .context("token discovery deadline exceeded")?;
    let response = client
        .get(url)
        .timeout(remaining.min(Duration::from_millis(2500)))
        .header("Accept", "application/json")
        .header("Accept-Encoding", "identity")
        .send()?;
    ensure!(
        response.status() == reqwest::StatusCode::OK,
        "token index response is unavailable"
    );
    for name in [
        "content-type",
        "content-length",
        "content-encoding",
        "transfer-encoding",
    ] {
        ensure!(
            response.headers().get_all(name).iter().count() <= 1,
            "ambiguous token response headers"
        );
    }
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .context("token response content type missing")?;
    ensure!(
        content_type
            .split(';')
            .next()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json")),
        "token response is not JSON"
    );
    ensure!(
        response
            .headers()
            .get("content-encoding")
            .is_none_or(|v| v == "identity"),
        "compressed token response refused"
    );
    ensure!(
        response
            .content_length()
            .is_none_or(|n| n <= MAX_BYTES as u64),
        "token response exceeds size limit"
    );
    let mut body = Vec::new();
    response.take(MAX_BYTES as u64 + 1).read_to_end(&mut body)?;
    ensure!(
        body.len() <= MAX_BYTES && Instant::now() <= deadline,
        "token response exceeds size or time limit"
    );
    let value = protocol::loads(&body)?;
    ensure!(value.is_object(), "token response must be an object");
    Ok(value)
}
fn text(value: &Value) -> Result<&str> {
    value.as_str().context("token field must be text")
}
fn hex32(value: &str) -> Result<()> {
    ensure!(
        value.len() == 64
            && value
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
        "token identifier must be canonical lowercase hex"
    );
    Ok(())
}
fn raw(value: &Value) -> Result<u128> {
    let value = text(value)?;
    ensure!(
        !value.is_empty()
            && value.len() <= 39
            && value.bytes().all(|c| c.is_ascii_digit())
            && (value == "0" || !value.starts_with('0')),
        "token amount must be canonical unsigned text"
    );
    value.parse().context("token amount overflow")
}
fn amount(value: &Value) -> Result<u64> {
    let n = raw(value)?;
    ensure!(
        n > 0 && n <= i64::MAX as u128,
        "token cell amount is outside the supported profile"
    );
    Ok(n as u64)
}
fn integer(value: &Value) -> Result<u64> {
    value
        .as_u64()
        .context("token field must be an unsigned integer")
}
fn array(value: &Value) -> Result<&Vec<Value>> {
    let values = value.as_array().context("token field must be an array")?;
    ensure!(values.len() <= MAX_ROWS, "token row count exceeds limit");
    Ok(values)
}
fn current_ms() -> Result<u64> {
    u64::try_from(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())
        .context("clock overflow")
}
fn fresh(value: &Value, now: u64) -> Result<u64> {
    let timestamp = integer(value)?;
    ensure!(
        (-5000..=120_000).contains(&(now as i128 - timestamp as i128)),
        "token index timestamp is stale"
    );
    Ok(timestamp)
}
fn script(owner: &str, tokens: u64, scheme: u8) -> Result<(Vec<u8>, String)> {
    hex32(owner)?;
    let program = token_program(tokens, &hex::decode(owner)?, scheme)?;
    let public = hex::encode(spk(&program));
    Ok((program, public))
}
fn candidate(
    owner: &str,
    tokens: u64,
    txid: &str,
    index: u32,
    carrier: Option<u64>,
) -> Result<Value> {
    hex32(txid)?;
    let (_, expected) = script(owner, tokens, 0)?;
    Ok(json!({
    "asset":"soluni504e",
    "amount_raw":tokens.to_string(),
    "outpoint":{
    "transactionId":txid,
    "index":index
    },
    "utxoEntry":{
    "amount":carrier.map(|n|n.to_string()),
    "scriptPublicKey":{
    "version":0,
    "scriptPublicKey":expected
    },
    "isCoinbase":false,
    "covenantId":TOKEN_ID
    }
    }))
}
fn primary(document: &Value, owner: &str, now: u64) -> Result<Snapshot> {
    hex32(owner)?;
    let meta = &document["meta"];
    ensure!(
        meta["network"] == "mainnet" && meta["stale"] == false && meta["source_caught_up"] == true,
        "Kasvio token index is stale or incomplete"
    );
    for key in ["snapshot_at", "source_updated_at"] {
        let timestamp = chrono::DateTime::parse_from_rfc3339(text(&meta[key])?)?.timestamp_millis();
        ensure!(
            (-5000..=120_000).contains(&(now as i128 - timestamp as i128)),
            "Kasvio token snapshot timestamp is stale"
        );
    }
    let generation = text(&meta["generation"])?;
    ensure!(
        !generation.is_empty()
            && generation.len() <= 78
            && generation != "0"
            && !generation.starts_with('0')
            && generation.bytes().all(|c| c.is_ascii_digit()),
        "Kasvio generation is invalid"
    );
    let run = text(&meta["source_run"])?;
    ensure!(
        !run.is_empty() && run.len() <= 256 && run.bytes().all(|c| (32..=126).contains(&c)),
        "Kasvio source run is invalid"
    );
    hex32(text(&meta["source_fingerprint"])?)?;
    hex32(text(&meta["decoder_fingerprint"])?)?;
    let data = &document["data"];
    ensure!(
        data["covenant_id"] == TOKEN_ID
            && data["owner_scheme"] == 0
            && data["owner_value"] == owner
            && data["basis"] == "indexed_unspent_outputs"
            && data["available"] == true,
        "Kasvio owner balance is unavailable or mismatched"
    );
    let total = raw(&data["balance_raw"])?;
    let outputs = array(&data["outputs"])?;
    ensure!(
        raw(&data["output_count"])? == outputs.len() as u128,
        "Kasvio output count differs"
    );
    let mut seen = BTreeSet::new();
    let mut cells = Vec::new();
    let mut sum = 0u128;
    for output in outputs {
        ensure!(
            output["covenant_id"] == TOKEN_ID
                && output["owner_scheme"] == 0
                && output["owner_value"] == owner
                && output["basis"] == "indexed_unspent_outputs",
            "Kasvio cell ownership differs"
        );
        let tokens = amount(&output["balance_raw"])?;
        let txid = text(&output["txid"])?;
        let index = u32::try_from(integer(&output["output_index"])?)
            .context("token output index overflow")?;
        ensure!(
            seen.insert((txid.to_owned(), index)),
            "duplicate Kasvio token cell"
        );
        sum = sum
            .checked_add(tokens as u128)
            .context("token sum overflow")?;
        cells.push(candidate(owner, tokens, txid, index, None)?);
    }
    ensure!(sum == total, "Kasvio token total differs from its cells");
    Ok(Snapshot { total, cells })
}
fn scheme(value: &Value) -> Result<u8> {
    match text(value)? {
        "00" => Ok(0),
        "01" => Ok(1),
        "02" => Ok(2),
        "03" => Ok(3),
        "04" => Ok(4),
        _ => anyhow::bail!("unsupported token owner scheme"),
    }
}
fn fallback(
    summary: &Value,
    document: &Value,
    owner: &str,
    dag: &Value,
    now: u64,
) -> Result<Snapshot> {
    hex32(owner)?;
    ensure!(
        summary["network"] == "mainnet"
            && document["network"] == "mainnet"
            && dag["networkName"] == "kaspa-mainnet",
        "Kascov token network differs"
    );
    let generated = fresh(&summary["generated_at_ms"], now)?;
    fresh(&summary["tip_at_ms"], now)?;
    let cells_generated = fresh(&document["generated_at_ms"], now)?;
    ensure!(
        (generated as i128 - cells_generated as i128).abs() <= 30_000,
        "Kascov snapshots differ in time"
    );
    let node_daa = crate::config::uint(&dag["virtualDaaScore"])?;
    let index_daa = integer(&summary["tip_daa"])?;
    ensure!(
        index_daa <= node_daa && node_daa - index_daa <= 1200,
        "Kascov token index is behind consensus"
    );
    let token = &summary["token"];
    ensure!(
        token["covenant_id"] == TOKEN_ID
            && document["token_id"] == TOKEN_ID
            && token["claimed_decimals"] == 8
            && token["claimed_name"] == "Soluni504E"
            && token["status"] == "verified",
        "Kascov token identity differs"
    );
    ensure!(
        token["standard"]["template_hash"] == TEMPLATE
            && token["standard"]["conformant"] == true
            && token["unresolved_cells"] == 0
            && summary["validation"]["status"] == "verified"
            && summary["validation"]["unresolved_cells"] == 0,
        "Kascov token evidence is unresolved"
    );
    for key in ["omitted_over_limit", "omitted_unproven", "omitted_unvalued"] {
        ensure!(document[key] == 0, "Kascov token cells were omitted");
    }
    let mut grouped: BTreeMap<(u8, String), u128> = BTreeMap::new();
    let mut counts: BTreeMap<(u8, String), u64> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut cells = Vec::new();
    for row in array(&document["cells"])? {
        let tokens = amount(&row["amount_str"])?;
        let owner_scheme = scheme(&row["owner_scheme"])?;
        let raw_owner = text(&row["owner"])?;
        ensure!(
            raw_owner.is_ascii()
                && raw_owner.len() == 66
                && &raw_owner[..2] == text(&row["owner_scheme"])?,
            "Kascov cell owner prefix differs"
        );
        let row_owner = &raw_owner[2..];
        hex32(row_owner)?;
        ensure!(
            row["class"] == ZERO
                && row["extension_commitment"] == ZERO
                && row["borrow_scheme"] == "00"
                && row["borrow_guard"] == ZERO
                && row["is_minter"] == false,
            "Kascov cell has unsupported control state"
        );
        let (program, expected) = script(row_owner, tokens, owner_scheme)?;
        ensure!(
            program.len() == 4031
                && text(&row["program_hex"])? == hex::encode(program)
                && row["script_hex"] == expected,
            "Kascov token program differs from the pinned local profile"
        );
        let outpoint = text(&row["outpoint"])?;
        let (txid, index) = outpoint
            .split_once(':')
            .context("Kascov outpoint missing")?;
        hex32(txid)?;
        let index = raw(&json!(index))?;
        let index = u32::try_from(index).context("token output index overflow")?;
        ensure!(
            seen.insert((txid.to_owned(), index)),
            "duplicate Kascov token cell"
        );
        let key = (owner_scheme, row_owner.to_owned());
        let sum = grouped.entry(key.clone()).or_default();
        *sum = sum
            .checked_add(tokens as u128)
            .context("token sum overflow")?;
        *counts.entry(key).or_default() += 1;
        if owner_scheme == 0 && row_owner == owner {
            let carrier = integer(&row["value_sompi"])?;
            ensure!(carrier > 0, "Kascov token carrier is empty");
            cells.push(candidate(owner, tokens, txid, index, Some(carrier))?);
        }
    }
    let mut reported = BTreeMap::new();
    for balance in array(&summary["balances"])? {
        let owner_scheme = scheme(&balance["owner_scheme"])?;
        let raw_owner = text(&balance["owner"])?;
        let balance_owner = if owner_scheme == 3 {
            raw_owner.strip_prefix("script:").unwrap_or(raw_owner)
        } else {
            raw_owner
        };
        hex32(balance_owner)?;
        let key = (owner_scheme, balance_owner.to_owned());
        ensure!(
            balance["class"] == ZERO
                && integer(&balance["cells"])? == counts.get(&key).copied().unwrap_or(0),
            "Kascov grouped cell count differs"
        );
        ensure!(
            reported
                .insert(key, raw(&balance["balance_str"])?)
                .is_none(),
            "duplicate Kascov grouped balance"
        );
    }
    ensure!(
        reported == grouped,
        "Kascov grouped balances differ from complete cells"
    );
    let total = grouped.get(&(0, owner.to_owned())).copied().unwrap_or(0);
    Ok(Snapshot { total, cells })
}

#[cfg(test)]
#[path = "token_index_tests.rs"]
mod tests;
