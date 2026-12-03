//! Bounded public HTTPS collection. Credentials never enter observations or errors.
mod control;
mod fifty;
mod outcome;
pub use outcome::NoValidNumericSources;
mod request;
mod response;
mod transport;
use anyhow::{Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
pub use control::{Cancellation, HttpLimits};
use response::decode;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
pub use transport::{FetchError, is_public_address, validate_destination};
use transport::{PublicHttps, Slots};
#[cfg(test)]
pub(crate) use transport::{Request, Response, Transport};
#[cfg(not(test))]
use transport::{Request, Transport};

#[derive(Clone)]
pub struct HttpWorker {
    credentials: Value,
    transport: Arc<dyn Transport>,
    slots: Arc<Slots>,
    limits: HttpLimits,
}
impl HttpWorker {
    /// Deterministic fixtures are compiled only into the unit-test binary.
    #[cfg(test)]
    pub(crate) fn with_transport(
        credentials: Value,
        transport: Arc<dyn Transport>,
    ) -> Result<Self> {
        ensure!(
            credentials.is_null() || credentials.is_object(),
            "credentials must be an object"
        );
        Ok(Self {
            credentials,
            transport,
            slots: Arc::new(Slots::new(HttpLimits::default().concurrency)),
            limits: HttpLimits::default(),
        })
    }
    pub fn new(credentials: Value) -> Result<Self> {
        Self::with_limits(credentials, HttpLimits::default())
    }
    pub fn with_limits(credentials: Value, limits: HttpLimits) -> Result<Self> {
        limits.validate()?;
        ensure!(
            credentials.is_null() || credentials.is_object(),
            "credentials must be an object"
        );
        Ok(Self {
            credentials,
            transport: Arc::new(PublicHttps::new(limits.dns_concurrency, limits.concurrency)),
            slots: Arc::new(Slots::new(limits.concurrency)),
            limits,
        })
    }
    #[cfg(test)]
    pub(crate) fn collect(
        &self,
        manifest: &Value,
        round_index: u64,
        now: Option<u64>,
    ) -> Result<Value> {
        self.collect_cancellable(manifest, round_index, now, &Cancellation::default())
    }
    #[cfg(test)]
    pub(crate) fn collect_cancellable(
        &self,
        manifest: &Value,
        round_index: u64,
        now: Option<u64>,
        cancellation: &Cancellation,
    ) -> Result<Value> {
        ensure!(!cancellation.is_cancelled(), "collection cancelled");
        crate::protocol::validate_collection(manifest)?;
        let job = manifest;
        let hash = hex::encode(Sha256::digest(crate::protocol::canonical(job)?));
        self.collect_validated(job, round_index, now, cancellation, &hash, None)
    }
    fn collect_validated(
        &self,
        job: &Value,
        round_index: u64,
        now: Option<u64>,
        cancellation: &Cancellation,
        hash: &str,
        minimum: Option<usize>,
    ) -> Result<Value> {
        let sources = job["sources"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("missing sources"))?;
        let source_authorized = |source: &Value| -> Result<()> {
            for auth in Self::auth_items(source) {
                let c = &self.credentials[auth["ref"].as_str().unwrap_or("")];
                ensure!(
                    c["job_hashes"]
                        .as_array()
                        .is_some_and(|v| v.iter().any(|h| h.as_str() == Some(hash))),
                    "credential job not authorized"
                );
                ensure!(
                    c["public_response"] == true,
                    "credential_response_not_public"
                );
            }
            Ok(())
        };
        // Historical profiles require every requested credential up front.
        // Fifty permits one successful source: an unauthorized source is skipped,
        // never fetched and never allowed to block independent public sources.
        if minimum.is_none() {
            for source in sources {
                source_authorized(source)?;
            }
        }
        let start = job["time"]["start"].as_u64().unwrap_or(0);
        let step = job["time"]["step"].as_u64().unwrap_or(0);
        ensure!(round_index == 0, "only one query is supported");
        let target = start;
        let started_at = now.unwrap_or(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs());
        let window = job["time"]["window"].as_u64().unwrap_or(step.min(60));
        let end = target
            .checked_add(window)
            .ok_or_else(|| anyhow::anyhow!("invalid window"))?;
        ensure!(
            target < job["time"]["end"].as_u64().unwrap_or(0)
                && target <= started_at
                && started_at < end,
            "outside collection window"
        );
        let started = Instant::now();
        let deadline = started + Duration::from_secs(end - started_at);
        let observations: Vec<Value> = std::thread::scope(|scope| -> Result<Vec<Value>> {
            let handles: Vec<_> = sources
                .iter()
                .enumerate()
                .map(|(index, source)| {
                    let authorized=source_authorized(source).is_ok();
                    std::thread::Builder::new()
                        .name(format!("oracle-source-{index}"))
                        .spawn_scoped(scope, move || {
                            if !authorized {return json!({"source_index":index,"status":"error","error":"credential_unavailable_or_unauthorized"});}
                            self.collect_source(
                                job,
                                index,
                                source,
                                target,
                                started_at,
                                started,
                                deadline,
                                cancellation,
                                minimum.is_some(),
                            )
                        })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| {
                    let handle = handle.map_err(anyhow::Error::from)?;
                    handle
                        .join()
                        .map_err(|_| anyhow::anyhow!("source worker panicked"))
                })
                .collect()
        })?;
        let successes: Vec<_> = observations
            .iter()
            .filter(|v| v["status"] == "ok")
            .collect();
        ensure!(!cancellation.is_cancelled(), "collection cancelled");
        let required = minimum.unwrap_or_else(|| {
            job["policy"]["min"]
                .as_u64()
                .unwrap_or(sources.len() as u64) as usize
        });
        if successes.len() < required {
            if minimum.is_some() {
                return Err(outcome::completed_failure(&observations));
            }
            bail!("minimum successful sources not met");
        }
        ensure!(Instant::now() < deadline, "collection window elapsed");
        let result = json!({"round_index":round_index,"target":target,"collected_at":started_at+started.elapsed().as_secs(),"observations":observations});
        crate::protocol::canonical(&result)?;
        Ok(result)
    }
    #[allow(clippy::too_many_arguments)]
    fn collect_source(
        &self,
        job: &Value,
        index: usize,
        source: &Value,
        target: u64,
        started_at: u64,
        started: Instant,
        collection_deadline: Instant,
        cancellation: &Cancellation,
        collection: bool,
    ) -> Value {
        let mut observation = json!({"source_index":index,"status":"error","error":"fetch_failed"});
        for attempt in 0..source["tries"].as_u64().unwrap_or(1) {
            if cancellation.is_cancelled() || Instant::now() >= collection_deadline {
                break;
            }
            if attempt > 0 {
                let delay = Duration::from_millis(
                    self.limits
                        .retry_backoff_ms
                        .saturating_mul(1 << (attempt - 1)),
                );
                if !cancellation.wait(delay, collection_deadline) {
                    break;
                }
            }
            let deadline = collection_deadline.min(
                Instant::now()
                    + Duration::from_millis(
                        source["timeout"]
                            .as_u64()
                            .unwrap_or(10000)
                            .min(self.limits.attempt_timeout_ms),
                    ),
            );
            let fetched = (|| {
                let _slot = self
                    .slots
                    .acquire_cancellable(deadline, cancellation)
                    .map_err(|error| {
                        if error.0 == "cancelled" {
                            error
                        } else {
                            FetchError("http_budget_unavailable")
                        }
                    })?;
                if cancellation.is_cancelled() {
                    return Err(FetchError("cancelled"));
                }
                self.transport
                    .fetch_cancellable(self.prepare(source)?, deadline, cancellation)
            })();
            let response = match fetched {
                Ok(r) => r,
                Err(e) => {
                    observation["error"] = json!(e.0);
                    if !matches!(
                        e.0,
                        "timeout"
                            | "dns_timeout"
                            | "dns_busy"
                            | "dns_failure"
                            | "fetch_failed"
                            | "http_status"
                            | "truncated_response"
                    ) {
                        break;
                    }
                    continue;
                }
            };
            let limit = source["limit"].as_u64().unwrap_or(1048576) as usize;
            let decoded = decode(&response.bytes, &response.encoding, limit);
            let extracted = decoded.and_then(|bytes| {
                if collection {
                    crate::protocol::extract_collection_bytes(job, index, &bytes, target)
                } else {
                    crate::protocol::extract_bytes(job, index, &bytes, target)
                }
            });
            match extracted {
                Ok(Value::Object(mut map)) if Instant::now() < deadline => {
                    map.insert("source_index".into(), json!(index));
                    map.insert("status".into(), json!("ok"));
                    map.insert(
                        "response_sha256".into(),
                        json!(hex::encode(Sha256::digest(&response.bytes))),
                    );
                    map.insert(
                        "fetched_at".into(),
                        json!(started_at + started.elapsed().as_secs()),
                    );
                    let result = Value::Object(map);
                    if crate::protocol::canonical(&result).is_ok() {
                        return result;
                    }
                    observation["error"] = json!("invalid_response");
                }
                Ok(_) if Instant::now() >= deadline => observation["error"] = json!("timeout"),
                _ => observation["error"] = json!("invalid_response"),
            }
        }
        if cancellation.is_cancelled() {
            observation["error"] = json!("cancelled");
        }
        observation
    }
}
#[cfg(test)]
mod tests;

#[cfg(test)]
mod outcome_tests;
