//! Dropping an in-flight async request/body future aborts it without detached workers.
use super::{FetchError, FetchResult, remaining};
use crate::http::Cancellation;
use std::{
    future::Future,
    sync::OnceLock,
    time::{Duration, Instant},
};

pub(super) fn run<F: Future>(
    future: F,
    deadline: Instant,
    cancellation: &Cancellation,
) -> FetchResult<F::Output> {
    static RUNTIME: OnceLock<Result<tokio::runtime::Runtime, String>> = OnceLock::new();
    let runtime = RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .max_blocking_threads(2)
                .enable_all()
                .build()
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(|_| FetchError("fetch_failed"))?;
    runtime.block_on(async {
        let mut future = std::pin::pin!(future);
        loop {
            if cancellation.is_cancelled() {
                return Err(FetchError("cancelled"));
            }
            let wait = remaining(deadline)?.min(Duration::from_millis(20));
            if let Ok(result) = tokio::time::timeout(wait, future.as_mut()).await {
                return Ok(result);
            }
        }
    })
}

/// RequestBuilder::send creates timeout timers eagerly. Defer that call until
/// the first poll inside our runtime, including callers on ordinary OS threads.
pub(super) fn request(
    builder: reqwest::RequestBuilder,
    deadline: Instant,
    cancellation: &Cancellation,
) -> FetchResult<reqwest::Result<reqwest::Response>> {
    run(async move { builder.send().await }, deadline, cancellation)
}
