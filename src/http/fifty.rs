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

#[cfg(test)]
mod retained_evidence_tests {
    use super::*;
    struct MixedSources(Vec<u8>);
    impl Transport for MixedSources {
        fn fetch(&self, request: Request, _: Instant) -> std::result::Result<Response, FetchError> {
            Ok(Response {
                bytes: if request.url.path() == "/large" {
                    self.0.clone()
                } else {
                    br#"{"price":42}"#.to_vec()
                },
                encoding: "identity".into(),
            })
        }
    }
    fn collect_mixed_sources(body: Vec<u8>) -> Result<Value> {
        let worker = HttpWorker::with_transport(json!({}), Arc::new(MixedSources(body)))?;
        let source = |path| {
            json!({
                "url":format!("https://api.example.com/{path}"),
                "profile":"get-json/1",
                "select":{"kind":"pointer","path":"/price"},
                "as":"json","stamp":null,"limit":4194304
            })
        };
        let manifest = crate::fifty_manifest::make_manifest(
            &json!({"name":"mixed sources","query_at":1_000_000_000,
                "sources":[source("large"),source("numeric")]}),
            "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798",
            &"11".repeat(32),
        )?;
        worker.collect_fifty(&manifest, Some(1_000_000_000), &Cancellation::default())
    }
    #[test]
    fn bounded_nonnumeric_value_is_compacted_without_affecting_numeric_selection() -> Result<()> {
        let invalid_value = format!("\"{}\"", "x".repeat(12 * 1024));
        let body = format!("{{\"price\":{invalid_value}}}").into_bytes();
        let body_hash = hex::encode(Sha256::digest(&body));
        let observation = collect_mixed_sources(body)?;
        assert_eq!(observation["selected_source_index"], 1);
        assert_eq!(observation["selected_value"], "42");
        let excluded = &observation["observations"][0];
        assert_eq!(excluded["status"], "error");
        assert_eq!(excluded["error"], "invalid_numeric_value");
        assert!(excluded.get("value").is_none());
        assert_eq!(
            excluded["value_sha256"],
            hex::encode(Sha256::digest(invalid_value.as_bytes()))
        );
        assert_eq!(excluded["response_sha256"], body_hash);
        assert_eq!(observation["observations"][1]["value"], "42");
        assert!(crate::protocol::canonical(&observation)?.len() < 2048);
        Ok(())
    }
    #[test]
    fn oversized_selected_token_is_rejected_without_blocking_numeric_source() -> Result<()> {
        // The source body fits its transport budget; the selected token exceeds
        // the independent 16-KiB extraction bound and never reaches compaction.
        let body = format!("{{\"price\":\"{}\"}}", "x".repeat(3 * 1024 * 1024)).into_bytes();
        let observation = collect_mixed_sources(body)?;
        assert_eq!(observation["selected_source_index"], 1);
        assert_eq!(observation["selected_value"], "42");
        let rejected = &observation["observations"][0];
        assert_eq!(rejected["status"], "error");
        assert_eq!(rejected["error"], "invalid_response");
        assert!(rejected.get("value").is_none());
        assert!(rejected.get("value_sha256").is_none());
        assert_eq!(observation["observations"][1]["value"], "42");
        assert!(crate::protocol::canonical(&observation)?.len() < 2048);
        Ok(())
    }
}
