//! The atomic profile reuses the bounded HTTPS transport and credential checks.
use super::*;
use anyhow::Context;
use std::io::Read;
fn random_index(count: usize, mut random: impl Read) -> Result<usize> {
    ensure!((1..=3).contains(&count), "invalid source count");
    let bound = 256 - 256 % count;
    loop {
        let mut byte = [0];
        random.read_exact(&mut byte)?;
        if usize::from(byte[0]) < bound {
            return Ok(usize::from(byte[0]) % count);
        }
    }
}
fn numeric_value(observation: &Value) -> Result<String> {
    let raw = observation["value"]
        .as_str()
        .context("missing source value")?;
    let value = if raw.starts_with('"') {
        serde_json::from_str::<String>(raw)?
    } else {
        raw.to_owned()
    };
    crate::fifty::parse_decimal(&value)?;
    Ok(value)
}
impl HttpWorker {
    /// Call once per job and persist the returned observation before signing.
    /// Rebuilds must reuse selected_value, including after a changed job head.
    pub fn collect_fifty(
        &self,
        manifest: &Value,
        now: Option<u64>,
        cancellation: &Cancellation,
    ) -> Result<Value> {
        crate::fifty_manifest::validate(manifest)?;
        let now = now.unwrap_or(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs());
        let query = manifest["query_at"].as_u64().context("query time")?;
        ensure!(now >= query, "future query is not due");
        let mut transport = crate::fifty_manifest::legacy_collection_manifest(manifest)?;
        // Past one-shot requests execute when first discovered, without inventing
        // a recurring interval or silently expiring before discovery.
        transport["time"]["start"] = json!(now);
        transport["time"]["end"] = json!(now.checked_add(300).context("query time overflow")?);
        crate::protocol::validate_collection(&transport)?;
        let hash = crate::fifty_manifest::hash(manifest)?;
        let mut result =
            self.collect_validated(&transport, 0, Some(now), cancellation, &hash, Some(1))?;
        let mut candidates = Vec::new();
        for observation in result["observations"]
            .as_array_mut()
            .context("observations")?
        {
            if observation["status"] != "ok" {
                continue;
            }
            match numeric_value(observation) {
                Ok(value) => candidates.push((observation["source_index"].clone(), value)),
                Err(_) => {
                    // Retain a hash and metadata for excluded bounded lexemes;
                    // only representable numeric values enter source selection.
                    if let Some(raw) = observation["value"].as_str() {
                        observation["value_sha256"] =
                            json!(hex::encode(Sha256::digest(raw.as_bytes())));
                    }
                    observation
                        .as_object_mut()
                        .context("observation object")?
                        .remove("value");
                    observation["status"] = json!("error");
                    observation["error"] = json!("invalid_numeric_value");
                }
            }
        }
        ensure!(!cancellation.is_cancelled(), "collection cancelled");
        if candidates.is_empty() {
            return Err(outcome::completed_failure(
                result["observations"].as_array().context("observations")?,
            ));
        }
        let chosen =
            &candidates[random_index(candidates.len(), std::fs::File::open("/dev/urandom")?)?];
        result["manifest_hash"] = json!(hash);
        result["selected_source_index"] = chosen.0.clone();
        result["selected_value"] = json!(chosen.1);
        result["source_policy"] = json!(crate::fifty_manifest::SOURCE_POLICY);
        result["query_at"] = json!(query);
        Ok(result)
    }
}
