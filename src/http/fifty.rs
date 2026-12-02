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
        let candidates: Vec<Value> = result["observations"]
            .as_array()
            .context("observations")?
            .iter()
            .filter(|o| o["status"] == "ok")
            .filter_map(|o| numeric_value(o).ok().map(|value| (o.clone(), value)))
            .map(|(mut o, value)| {
                o["numeric_value"] = json!(value);
                o
            })
            .collect();
        ensure!(
            !candidates.is_empty(),
            "no successful numeric source response"
        );
        let chosen =
            &candidates[random_index(candidates.len(), std::fs::File::open("/dev/urandom")?)?];
        result["manifest_hash"] = json!(hash);
        result["selected_source_index"] = chosen["source_index"].clone();
        result["selected_value"] = chosen["numeric_value"].clone();
        result["source_policy"] = json!(crate::fifty_manifest::SOURCE_POLICY);
        result["query_at"] = json!(query);
        Ok(result)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sampling_rejects_modulo_bias_and_rng_failure() -> Result<()> {
        assert_eq!(random_index(3, &[255, 254][..])?, 2);
        assert_eq!(random_index(1, &[255][..])?, 0);
        assert!(random_index(3, &[255][..]).is_err());
        assert!(random_index(0, &[0][..]).is_err());
        Ok(())
    }
}
