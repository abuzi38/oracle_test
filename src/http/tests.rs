use super::*;
use std::{
    io::Write,
    sync::atomic::{AtomicUsize, Ordering},
};
struct Fixture {
    bytes: Vec<u8>,
    encoding: String,
    failures: usize,
    calls: AtomicUsize,
}
impl Transport for Fixture {
    fn fetch(
        &self,
        _request: Request,
        _deadline: Instant,
    ) -> std::result::Result<transport::Response, FetchError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n < self.failures {
            Err(FetchError("http_status"))
        } else {
            Ok(transport::Response {
                bytes: self.bytes.clone(),
                encoding: self.encoding.clone(),
            })
        }
    }
}
fn manifest() -> Value {
    crate::job_builder::make_manifest(
        &json!({
        "name":"HTTP security fixture",
        "query_at":1800000000u64,
        "sources":[
        {
        "url":"https://api.example.com/data",
        "profile":"get-json/1",
        "select":{
        "kind":"pointer",
        "path":"/price"
        },
        "as":"json",
        "stamp":null,
        "limit":4096
        }
        ]
        }),
        "1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f",
        1800000000,
        &"22".repeat(32),
    )
    .unwrap()
}
fn fixture(bytes: Vec<u8>, encoding: &str, failures: usize) -> Arc<Fixture> {
    Arc::new(Fixture {
        bytes,
        encoding: encoding.into(),
        failures,
        calls: AtomicUsize::new(0),
    })
}
#[test]
fn typed_results_keep_only_selected_value_and_hash() {
    let data = br#"{"price":"12.34","private":"never publish this"}"#.to_vec();
    let f = fixture(data.clone(), "identity", 0);
    let worker = HttpWorker::with_transport(json!({}), f).unwrap();
    let result = worker.collect(&manifest(), 0, Some(1800000000)).unwrap();
    let o = &result["observations"][0];
    assert_eq!(o["value"], r#""12.34""#);
    assert!(o.get("raw_response").is_none());
    assert!(!result.to_string().contains("never publish"));
    assert_eq!(o["response_sha256"], hex::encode(Sha256::digest(data)));
}
#[test]
fn json_get_and_post_collect_exact_tokens_from_three_sources() {
    for post in [false, true] {
        let data = br#"{"price":1.230000000000000000000e-8,"private":"never publish"}"#.to_vec();
        let f = fixture(data.clone(), "identity", 0);
        let worker = HttpWorker::with_transport(json!({}), f.clone()).unwrap();
        let mut job = manifest();
        job["output"] = json!({"type":"json","unit":"value"});
        job["sources"][0]["as"] = json!("json");
        if post {
            job["sources"][0]["profile"] = json!("post-json/1");
            job["sources"][0]["body"] = json!("{}");
        }
        let source = job["sources"][0].clone();
        for i in 1..3 {
            let mut s = source.clone();
            s["url"] = json!(format!("https://api.example.com/{i}"));
            job["sources"].as_array_mut().unwrap().push(s);
        }
        job["policy"]["min"] = json!(3);
        let request = worker.prepare(&job["sources"][0]).unwrap();
        assert_eq!(request.method, if post { "POST" } else { "GET" });
        let collected = worker.collect(&job, 0, Some(1800000000)).unwrap();
        assert_eq!(f.calls.load(Ordering::SeqCst), 3);
        for row in collected["observations"].as_array().unwrap() {
            assert_eq!(row["value"], "1.230000000000000000000e-8");
            assert!(row.get("raw_response").is_none());
            assert_eq!(row["response_sha256"], hex::encode(Sha256::digest(&data)));
        }
        assert!(!collected.to_string().contains("never publish"));
    }
}
#[test]
fn gzip_json_preserves_selected_token_without_exposing_response_body() {
    let body = br#"{"price":1.230000000000000000000e-8,"private":"never publish this"}"#;
    let mut enc = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
    enc.write_all(body).unwrap();
    let data = enc.finish().unwrap();
    let worker = HttpWorker::with_transport(json!({}), fixture(data.clone(), "gzip", 0)).unwrap();
    let result = worker.collect(&manifest(), 0, Some(1800000000)).unwrap();
    let row = &result["observations"][0];
    assert_eq!(row["value"], "1.230000000000000000000e-8");
    assert_eq!(row["response_sha256"], hex::encode(Sha256::digest(data)));
    assert!(row.get("raw_response").is_none());
    assert!(!result.to_string().contains("never publish"));
    assert!(result.get("aggregate").is_none());
}
#[test]
fn retries_and_job_authorization_are_bounded() {
    let f = fixture(br#"{"price":"1"}"#.to_vec(), "identity", 1);
    let worker = HttpWorker::with_transport(
        json!({
        "secret":{
        "value":"do-not-disclose",
        "hosts":[
        "api.example.com"
        ],
        "job_hashes":[

        ],
        "public_response":true
        }
        }),
        f.clone(),
    )
    .unwrap();
    let mut job = manifest();
    job["sources"][0]["tries"] = json!(2);
    assert!(worker.collect(&job, 0, Some(1800000000)).is_ok());
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
    job["sources"][0]["auth"] =
        json!({"ref":"secret","in":"header","name":"Authorization","prefix":"Bearer "});
    let error = worker
        .collect(&job, 0, Some(1800000000))
        .unwrap_err()
        .to_string();
    assert!(error.contains("credential job not authorized"));
    assert!(!error.contains("do-not-disclose"));
    assert_eq!(f.calls.load(Ordering::SeqCst), 2);
}
#[test]
fn credentials_require_host_and_public_response_opt_in() {
    let mut job = manifest();
    job["sources"][0]["auth"] = json!({"ref":"secret","in":"cookie","name":"session"});
    let mut worker=HttpWorker::new(json!({"secret":{"value":"abc;evil=yes","hosts":["api.example.com"],"public_response":true}})).unwrap();
    assert_eq!(
        worker.prepare(&job["sources"][0]).err().unwrap().0,
        "invalid_credential"
    );
    worker.credentials["secret"]["value"] = json!("safe");
    worker.credentials["secret"]["hosts"] = json!(["other.example.com"]);
    assert_eq!(
        worker.prepare(&job["sources"][0]).err().unwrap().0,
        "credential_host_denied"
    );
    worker.credentials["secret"]["hosts"] = json!(["api.example.com"]);
    worker.credentials["secret"]["public_response"] = json!(false);
    assert_eq!(
        worker.prepare(&job["sources"][0]).err().unwrap().0,
        "credential_response_not_public"
    );
}
#[test]
fn decoding_has_independent_size_and_member_limits() {
    let mut e = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
    e.write_all(&vec![b'a'; 8192]).unwrap();
    let bytes = e.finish().unwrap();
    assert!(decode(&bytes, "gzip", 4096).is_err());
    assert_eq!(decode(&bytes, "gzip", 8192).unwrap().len(), 8192);
    let mut all = vec![];
    for _ in 0..65 {
        let e = flate2::write::GzEncoder::new(vec![], flate2::Compression::default());
        all.extend(e.finish().unwrap());
    }
    assert!(decode(&all, "gzip", 4096).is_err());
}
#[test]
fn deflate_requires_complete_stream_without_trailing_data() {
    for zlib in [true, false] {
        let input = b"complete compressed response";
        let bytes = if zlib {
            let mut e = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::default());
            e.write_all(input).unwrap();
            e.finish().unwrap()
        } else {
            let mut e = flate2::write::DeflateEncoder::new(vec![], flate2::Compression::default());
            e.write_all(input).unwrap();
            e.finish().unwrap()
        };
        assert_eq!(decode(&bytes, "deflate", 4096).unwrap(), input);
        assert!(decode(&bytes[..bytes.len() - 1], "deflate", 4096).is_err());
        let mut trailing = bytes;
        trailing.extend(b"garbage");
        assert!(decode(&trailing, "deflate", 4096).is_err());
    }
}
#[test]
fn no_collection_outside_schedule() {
    let f = fixture(vec![], "identity", 0);
    let worker = HttpWorker::with_transport(json!({}), f.clone()).unwrap();
    assert!(worker.collect(&manifest(), 0, Some(1799999999)).is_err());
    assert!(worker.collect(&manifest(), 0, Some(1800000300)).is_err());
    assert_eq!(f.calls.load(Ordering::SeqCst), 0);
}

struct TimedFixture {
    active: AtomicUsize,
    maximum: AtomicUsize,
    calls: AtomicUsize,
    delay: Duration,
}
impl Transport for TimedFixture {
    fn fetch(
        &self,
        request: Request,
        deadline: Instant,
    ) -> std::result::Result<Response, FetchError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if request.url.path() == "/fail" {
            return Err(FetchError("http_status"));
        }
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.maximum.fetch_max(active, Ordering::SeqCst);
        let end = Instant::now() + self.delay;
        while Instant::now() < end && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        self.active.fetch_sub(1, Ordering::SeqCst);
        if Instant::now() >= deadline {
            Err(FetchError("timeout"))
        } else {
            Ok(Response {
                bytes: br#"{"price":"1.23"}"#.to_vec(),
                encoding: "identity".into(),
            })
        }
    }
}
fn timed(delay: Duration) -> Arc<TimedFixture> {
    Arc::new(TimedFixture {
        active: AtomicUsize::new(0),
        maximum: AtomicUsize::new(0),
        calls: AtomicUsize::new(0),
        delay,
    })
}
fn three_sources() -> Value {
    let mut job = manifest();
    let source = job["sources"][0].clone();
    for n in 1..3 {
        let mut s = source.clone();
        s["url"] = json!(format!("https://api.example.com/{n}"));
        job["sources"].as_array_mut().unwrap().push(s);
    }
    job["policy"]["min"] = json!(3);
    job
}
#[test]
fn parallel_sources_share_a_configurable_node_wide_budget() {
    let f = timed(Duration::from_millis(30));
    let mut worker = HttpWorker::with_transport(json!({}), f.clone()).unwrap();
    worker.slots = Arc::new(Slots::new(2));
    let job = three_sources();
    std::thread::scope(|scope| {
        let a = scope.spawn(|| worker.collect(&job, 0, Some(1800000000)));
        let b = scope.spawn(|| worker.collect(&job, 0, Some(1800000000)));
        assert_eq!(
            a.join().unwrap().unwrap()["observations"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        assert_eq!(
            b.join().unwrap().unwrap()["observations"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
    });
    assert_eq!(f.calls.load(Ordering::SeqCst), 6);
    assert_eq!(f.maximum.load(Ordering::SeqCst), 2);
}
// Exercise source isolation directly while retaining the public all-sources success rule.
fn collect_sources_independently(worker: &HttpWorker, job: &Value) -> Value {
    crate::protocol::validate_collection(job).unwrap();
    let started = Instant::now();
    let rows: Vec<_> = job["sources"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(index, source)| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                worker.collect_source(
                    job,
                    index,
                    source,
                    1800000000,
                    1800000000,
                    started,
                    started + Duration::from_secs(5),
                    &Cancellation::default(),
                    false,
                )
            }))
            .unwrap_or_else(
                |_| json!({"source_index":index,"status":"error","error":"fetch_failed"}),
            )
        })
        .collect();
    json!({"observations":rows})
}
#[test]
fn failing_source_is_isolated_and_other_sources_keep_their_order() {
    let f = timed(Duration::from_millis(5));
    let worker = HttpWorker::with_transport(json!({}), f.clone()).unwrap();
    let mut job = three_sources();
    job["sources"][1]["url"] = json!("https://api.example.com/fail");
    assert!(worker.collect(&job, 0, Some(1800000000)).is_err());
    let collected = collect_sources_independently(&worker, &job);
    for index in 0..3 {
        assert_eq!(collected["observations"][index]["source_index"], index);
    }
    assert_eq!(collected["observations"][0]["status"], "ok");
    assert_eq!(collected["observations"][1]["error"], "http_status");
    assert_eq!(collected["observations"][2]["status"], "ok");
}
#[test]
fn cancellation_interrupts_retry_backoff_without_more_attempts() {
    let f = fixture(vec![], "identity", usize::MAX);
    let mut worker = HttpWorker::with_transport(json!({}), f.clone()).unwrap();
    worker.limits.retry_backoff_ms = 2000;
    let mut job = manifest();
    job["sources"][0]["tries"] = json!(3);
    let cancellation = Cancellation::default();
    let token = cancellation.clone();
    let handle =
        std::thread::spawn(move || worker.collect_cancellable(&job, 0, Some(1800000000), &token));
    let end = Instant::now() + Duration::from_secs(1);
    while f.calls.load(Ordering::SeqCst) == 0 {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(1));
    }
    let cancelled = Instant::now();
    cancellation.cancel();
    assert!(handle.join().unwrap().is_err());
    assert!(cancelled.elapsed() < Duration::from_millis(250));
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
}
#[test]
fn per_attempt_budget_and_cancelled_slot_wait_are_enforced() {
    let f = timed(Duration::from_millis(100));
    let mut worker = HttpWorker::with_transport(json!({}), f.clone()).unwrap();
    worker.limits.attempt_timeout_ms = 10;
    let job = manifest();
    let start = Instant::now();
    assert!(worker.collect(&job, 0, Some(1800000000)).is_err());
    assert!(start.elapsed() < Duration::from_millis(200));
    let slots = Arc::new(Slots::new(1));
    let token = Cancellation::default();
    let _held = slots
        .acquire_cancellable(Instant::now() + Duration::from_secs(1), &token)
        .unwrap();
    token.cancel();
    assert_eq!(
        slots
            .acquire_cancellable(Instant::now() + Duration::from_secs(10), &token)
            .err()
            .unwrap()
            .0,
        "cancelled"
    );
}
#[test]
fn limits_reject_zero_and_unknown_fields_without_arbitrary_concurrency_ceiling() {
    for field in ["concurrency", "dns_concurrency", "attempt_timeout_ms"] {
        let mut v = serde_json::to_value(HttpLimits::default()).unwrap();
        v[field] = json!(0);
        let limits: HttpLimits = serde_json::from_value(v).unwrap();
        assert!(limits.validate().is_err());
    }
    assert!(serde_json::from_value::<HttpLimits>(json!({"unexpected":3})).is_err());
    let limits: HttpLimits =
        serde_json::from_value(json!({"concurrency":256,"dns_concurrency":32})).unwrap();
    assert!(limits.validate().is_ok());
}
struct PanicOneSource;
impl Transport for PanicOneSource {
    fn fetch(&self, request: Request, _: Instant) -> std::result::Result<Response, FetchError> {
        assert_ne!(
            request.url.path(),
            "/panic",
            "controlled source fixture panic"
        );
        Ok(Response {
            bytes: br#"{"price":"1.23"}"#.to_vec(),
            encoding: "identity".into(),
        })
    }
}
#[test]
fn source_worker_panic_keeps_other_results_and_uses_existing_protocol_error() {
    let worker = HttpWorker::with_transport(json!({}), Arc::new(PanicOneSource)).unwrap();
    let mut job = three_sources();
    job["sources"][1]["url"] = json!("https://api.example.com/panic");
    assert!(worker.collect(&job, 0, Some(1800000000)).is_err());
    let collected = collect_sources_independently(&worker, &job);
    assert_eq!(
        collected["observations"][1],
        json!({"source_index":1,"status":"error","error":"fetch_failed"})
    );
    assert_eq!(collected["observations"][0]["status"], "ok");
    assert_eq!(collected["observations"][2]["status"], "ok");
}

#[test]
fn authorized_header_query_and_cookie_credentials_stay_out_of_observations() {
    let mut job = manifest();
    job["sources"][0]["profile"] = json!("post-json/1");
    job["sources"][0]["body"] = json!(r#"{"request":"price"}"#);
    job["sources"][0]["auth"] = json!([
        {"ref":"secret","in":"header","name":"Authorization","mode":"basic"},
        {"ref":"secret","in":"query","name":"api_key"},
        {"ref":"secret","in":"cookie","name":"session"}
    ]);
    let hash = hex::encode(Sha256::digest(crate::protocol::canonical(&job).unwrap()));
    let worker = HttpWorker::with_transport(
        json!({
        "secret":{
        "value":"account:private-secret",
        "hosts":[
        "api.example.com"
        ],
        "job_hashes":[
        hash
        ],
        "public_response":true
        }
        }),
        fixture(
            br#"{"price":"1.2300","private":"exclude me"}"#.to_vec(),
            "identity",
            0,
        ),
    )
    .unwrap();
    let request = worker.prepare(&job["sources"][0]).unwrap();
    assert_eq!(request.method, "POST");
    assert_eq!(request.body.unwrap(), br#"{"request":"price"}"#);
    assert!(request.headers.contains(&(
        "Authorization".into(),
        format!("Basic {}", STANDARD.encode("account:private-secret"))
    )));
    assert!(
        request
            .headers
            .contains(&("Cookie".into(), "session=account:private-secret".into()))
    );
    assert!(
        request
            .url
            .query_pairs()
            .any(|(k, v)| k == "api_key" && v == "account:private-secret")
    );
    let result = worker.collect(&job, 0, Some(1800000000)).unwrap();
    assert_eq!(result["observations"][0]["value"], r#""1.2300""#);
    assert!(!result.to_string().contains("private-secret"));
    assert!(!result.to_string().contains("exclude me"));
}

#[test]
fn fifty_random_selection_preserves_a_complete_source_token() -> anyhow::Result<()> {
    let mut settings = json!({
    "name":"Fifty source choice",
    "query_at":1800000000,
    "sources":[
    {
    "url":"https://api.example.com/data",
    "profile":"get-json/1",
    "select":{
    "kind":"pointer",
    "path":"/price"
    },
    "as":"json",
    "stamp":null
    }
    ]
    });
    for i in 1..3 {
        let mut source = settings["sources"][0].clone();
        source["url"] = json!(format!("https://api.example.com/{i}"));
        settings["sources"].as_array_mut().unwrap().push(source);
    }
    let manifest = crate::fifty_manifest::make_manifest(
        &settings,
        "1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f",
        &"33".repeat(32),
    )?;
    let f = fixture(
        br#"{"price":1.230000000000000000000e-8,"private":"never publish"}"#.to_vec(),
        "identity",
        0,
    );
    let worker = HttpWorker::with_transport(json!({}), f.clone())?;
    let result = worker.collect_fifty(&manifest, Some(1800001000), &Cancellation::default())?;
    assert_eq!(f.calls.load(Ordering::SeqCst), 3);
    assert_eq!(result["selected_value"], "1.230000000000000000000e-8");
    assert!(result["selected_source_index"].as_u64().unwrap() < 3);
    assert_eq!(
        result["manifest_hash"],
        crate::fifty_manifest::hash(&manifest)?
    );
    assert!(!result.to_string().contains("never publish"));
    assert!(
        worker
            .collect_fifty(&manifest, Some(1799999999), &Cancellation::default())
            .is_err()
    );
    Ok(())
}
#[test]
fn fifty_rejects_non_numeric_results() -> anyhow::Result<()> {
    let old = manifest();
    let m = crate::fifty_manifest::make_manifest(
        &json!({"name":old["name"],"query_at":1800000000,"sources":old["sources"]}),
        old["owner"].as_str().unwrap(),
        &"33".repeat(32),
    )?;
    for body in [
        br#"{"price":"not-a-number"}"#.as_slice(),
        br#"{"price":true}"#.as_slice(),
        br#"{"price":null}"#.as_slice(),
    ] {
        let worker = HttpWorker::with_transport(json!({}), fixture(body.to_vec(), "identity", 0))?;
        assert!(
            worker
                .collect_fifty(&m, Some(1800000000), &Cancellation::default())
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn fifty_numeric_json_strings_preserve_decimal_content() -> anyhow::Result<()> {
    let old = manifest();
    let m = crate::fifty_manifest::make_manifest(
        &json!({"name":old["name"],"query_at":1800000000,"sources":old["sources"]}),
        old["owner"].as_str().unwrap(),
        &"33".repeat(32),
    )?;
    let worker = HttpWorker::with_transport(
        json!({}),
        fixture(br#"{"price":"60493.00000"}"#.to_vec(), "identity", 0),
    )?;
    let observation = worker.collect_fifty(&m, Some(1800000000), &Cancellation::default())?;
    assert_eq!(observation["selected_value"], "60493.00000");
    assert_eq!(observation["observations"][0]["value"], r#""60493.00000""#);
    Ok(())
}

#[test]
fn fifty_missing_credential_does_not_block_independent_public_source() -> Result<()> {
    let source = manifest()["sources"][0].clone();
    let mut private = source.clone();
    private["url"] = json!("https://api.example.com/private");
    private["auth"] =
        json!({"ref":"missing","in":"header","name":"Authorization","prefix":"Bearer "});
    let m = crate::fifty_manifest::make_manifest(
        &json!({"name":"mixed sources","query_at":1800000000,"sources":[private,source]}),
        "1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f",
        &"11".repeat(32),
    )?;
    let f = fixture(br#"{"price":"12.34"}"#.to_vec(), "identity", 0);
    let worker = HttpWorker::with_transport(json!({}), f.clone())?;
    let result = worker.collect_fifty(&m, Some(1800000000), &Cancellation::default())?;
    assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    assert_eq!(result["selected_source_index"], 1);
    assert_eq!(result["selected_value"], "12.34");
    assert_eq!(result["observations"][0]["status"], "error");
    Ok(())
}

#[test]
fn fifty_large_valid_manifest_collects_without_expanding_legacy_wire_limits() -> Result<()> {
    let old = manifest();
    let mut source = old["sources"][0].clone();
    let mut headers = serde_json::Map::new();
    for i in 0..6 {
        headers.insert(format!("X-Public-Fixture-{i}"), json!("a".repeat(850)));
    }
    source["headers"] = Value::Object(headers);
    let settings =
        json!({"name":"large public Fifty request","query_at":1800000000,"sources":[source]});
    for profile in [
        crate::fifty_manifest::PROFILE,
        crate::fifty_manifest::PROFILE_V2,
    ] {
        let mut settings = settings.clone();
        settings["profile"] = json!(profile);
        let m = crate::fifty_manifest::make_manifest(
            &settings,
            old["owner"].as_str().unwrap(),
            &"33".repeat(32),
        )?;
        let size = crate::protocol::canonical(&m)?.len();
        assert!((5 * 1024..7 * 1024).contains(&size), "fixture size {size}");
        let synthetic = crate::fifty_manifest::legacy_collection_manifest(&m)?;
        assert!(crate::protocol::canonical(&synthetic)?.len() > 4096);
        assert!(crate::protocol::validate(&synthetic).is_err());
        assert!(crate::protocol::pack_job(&synthetic).is_err());
        assert_eq!(
            crate::protocol::extract_bytes(&synthetic, 0, br#"{"price":12.3400}"#, 1800000000)?["value"],
            "12.3400"
        );
        let f = fixture(br#"{"price":12.3400}"#.to_vec(), "identity", 0);
        let worker = HttpWorker::with_transport(json!({}), f.clone())?;
        let result = worker.collect_fifty(&m, Some(1800000000), &Cancellation::default())?;
        assert_eq!(f.calls.load(Ordering::SeqCst), 1);
        assert_eq!(result["selected_value"], "12.3400");
        assert_eq!(result["manifest_hash"], crate::fifty_manifest::hash(&m)?);
        let mut oversized = m.clone();
        for i in 6..10 {
            oversized["sources"][0]["headers"][format!("X-Public-Fixture-{i}")] =
                json!("a".repeat(850));
        }
        assert!(crate::protocol::canonical(&oversized)?.len() > 8192);
        assert!(crate::fifty_manifest::validate(&oversized).is_err());
        assert!(
            worker
                .collect_fifty(&oversized, Some(1800000000), &Cancellation::default())
                .is_err()
        );
        assert_eq!(f.calls.load(Ordering::SeqCst), 1);
    }
    let transport_settings = json!({"name":settings["name"],"query_at":settings["query_at"],"sources":settings["sources"]});
    assert!(
        crate::job_builder::make_manifest(
            &transport_settings,
            old["owner"].as_str().unwrap(),
            1800000000,
            &"33".repeat(32)
        )
        .is_ok()
    );
    Ok(())
}
