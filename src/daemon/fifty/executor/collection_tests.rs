use super::*;
use crate::http::{FetchError, Request, Response, Transport};
use serde_json::json;
use std::sync::{Condvar, Mutex};

struct Delayed {
    entered: Arc<(Mutex<bool>, Condvar)>,
    release: Arc<(Mutex<bool>, Condvar)>,
}
impl Transport for Delayed {
    fn fetch(&self, request: Request, _: Instant) -> std::result::Result<Response, FetchError> {
        if request.url.path() == "/slow" {
            *self.entered.0.lock().unwrap() = true;
            self.entered.1.notify_all();
            let guard = self.release.0.lock().unwrap();
            let _guard = self
                .release
                .1
                .wait_timeout_while(guard, Duration::from_secs(3), |released| !*released)
                .unwrap();
        }
        Ok(Response {
            bytes: br#"{"price":42}"#.to_vec(),
            encoding: "identity".into(),
        })
    }
}
fn manifest(path: &str) -> Value {
    crate::fifty_manifest::make_manifest(
        &json!({"name":"parallel","query_at":1_000_000_000,
        "sources":[{"url":format!("https://api.example.com/{path}"),"profile":"get-json/1",
        "select":{"kind":"pointer","path":"/price"},"as":"json","stamp":null}]}),
        "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798",
        &"11".repeat(32),
    )
    .unwrap()
}
#[test]
fn slow_job_cannot_hold_fast_job_completion_and_pool_is_bounded() -> Result<()> {
    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let http = HttpWorker::with_transport(
        json!({}),
        Arc::new(Delayed {
            entered: entered.clone(),
            release: release.clone(),
        }),
    )?;
    let cancellation = Cancellation::default();
    let mut pool = Collections::new(2);
    assert!(pool.start("slow", &manifest("slow"), &http, &cancellation)?);
    let guard = entered.0.lock().unwrap();
    let (guard, timeout) = entered
        .1
        .wait_timeout_while(guard, Duration::from_secs(2), |entered| !*entered)
        .unwrap();
    assert!(*guard && !timeout.timed_out());
    drop(guard);
    assert!(pool.start("fast", &manifest("fast"), &http, &cancellation)?);
    assert!(!pool.start("third", &manifest("third"), &http, &cancellation)?);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !pool.completed.contains_key("fast") {
        ensure!(Instant::now() < deadline, "fast job waited behind slow job");
        pool.poll();
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        pool.completed["fast"].as_ref().unwrap()["selected_value"],
        "42"
    );
    assert!(pool.active.contains_key("slow"));
    // Uncommitted results consume capacity, so DB backpressure never recollects.
    assert!(!pool.start("third", &manifest("third"), &http, &cancellation)?);
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    while pool.completed.len() != 2 {
        ensure!(Instant::now() < deadline, "slow job did not finish");
        pool.poll();
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(pool.completed.len(), 2);
    Ok(())
}

#[test]
fn collection_completion_wakes_worker_after_result_is_available() -> Result<()> {
    let http = HttpWorker::with_transport(
        json!({}),
        Arc::new(Delayed {
            entered: Arc::new((Mutex::new(false), Condvar::new())),
            release: Arc::new((Mutex::new(true), Condvar::new())),
        }),
    )?;
    let (sender, receiver) = mpsc::sync_channel(1);
    let wake = Wake::new(sender);
    let mut pool = Collections::new(1);
    pool.set_wake(wake.clone());
    assert!(pool.start(
        "finished",
        &manifest("fast"),
        &http,
        &Cancellation::default()
    )?);
    receiver.recv_timeout(Duration::from_secs(2))?;
    wake.begin();
    pool.poll();
    assert_eq!(
        pool.completed["finished"].as_ref().unwrap()["selected_value"],
        "42"
    );
    assert!(pool.active.is_empty());
    assert!(pool.busy(), "uncommitted completion must retain capacity");
    wake.finish();
    Ok(())
}
