//! Tests the real DirectRpc/SDK ownership boundary against an isolated loopback peer.
#[path = "support/rpc_lifecycle/mod.rs"]
mod fixture;
use fixture::Server;
use oracle_node::chain::rpc::{DirectRpc, Rpc};
use serde_json::json;
use std::sync::{Arc, Barrier, atomic::Ordering};

// Catches eviction/orphan SDK tasks after local normalization/budget failures.
#[test]
fn local_response_errors_reuse_one_session_for_128_requests() {
    let server = Server::start();
    let rpc = DirectRpc::with_response_limit(&server.address, 1).unwrap();
    for _ in 0..128 {
        assert!(
            rpc.call("getInfo", &json!({}))
                .unwrap_err()
                .to_string()
                .contains("RPC response exceeds bound")
        );
        server.assert_sessions(1, 1);
    }
    server.assert_sessions(1, 1);
    assert_eq!(server.state.requests.load(Ordering::SeqCst), 129);
    drop(rpc);
    server.assert_sessions(1, 0);
}

// Catches remote application errors and local bad input being mistaken for transport loss.
#[test]
fn application_rejections_and_invalid_requests_preserve_the_session() {
    let server = Server::start();
    let rpc = DirectRpc::new(&server.address).unwrap();
    rpc.call("getInfo", &json!({})).unwrap();
    for _ in 0..128 {
        server.error_once("application policy refused request");
        assert!(
            rpc.call("getInfo", &json!({}))
                .unwrap_err()
                .to_string()
                .contains("application policy")
        );
        assert!(rpc.call("getBlock", &json!({})).is_err());
        server.assert_sessions(1, 1);
    }
    rpc.call("getInfo", &json!({})).unwrap();
    server.assert_sessions(1, 1);
}

// Catches parallel first-use handshakes that create SDK clients and discard losers without disconnect.
#[test]
fn concurrent_cold_calls_create_exactly_one_session() {
    let server = Server::start();
    let rpc = Arc::new(DirectRpc::new(&server.address).unwrap());
    let barrier = Arc::new(Barrier::new(16));
    std::thread::scope(|scope| {
        for _ in 0..16 {
            let rpc = rpc.clone();
            let barrier = barrier.clone();
            scope.spawn(move || {
                barrier.wait();
                rpc.call("getInfo", &json!({})).unwrap();
            });
        }
    });
    server.assert_sessions(1, 1);
    drop(rpc);
    server.assert_sessions(1, 0);
}

// Catches locks across requests, premature disconnect, and loss of a healthy delayed response.
#[test]
fn application_rejection_does_not_interrupt_an_inflight_call() {
    let server = Server::start();
    let rpc = DirectRpc::new(&server.address).unwrap();
    rpc.call("getInfo", &json!({})).unwrap();
    std::thread::scope(|scope| {
        let delayed = scope.spawn(|| rpc.call("getSelectedTipHash", &json!({})));
        server.wait_pending(1);
        server.error_once("application policy refused request");
        assert!(rpc.call("getInfo", &json!({})).is_err());
        rpc.call("getInfo", &json!({})).unwrap();
        server.assert_sessions(1, 1);
        server.respond_sink();
        assert_eq!(
            delayed.join().unwrap().unwrap()["selectedTipHash"],
            "11".repeat(32)
        );
    });
}

// Catches a dead cached SDK client surviving real gRPC transport failure.
#[test]
fn transport_failure_retires_session_and_next_call_reconnects() {
    let server = Server::start();
    let rpc = DirectRpc::new(&server.address).unwrap();
    rpc.call("getInfo", &json!({})).unwrap();
    server.error_once("fixture: close transport");
    assert!(rpc.call("getInfo", &json!({})).is_err());
    server.assert_sessions(1, 0);
    rpc.call("getInfo", &json!({})).unwrap();
    server.assert_sessions(2, 1);
    drop(rpc);
    server.assert_sessions(2, 0);
}

// RpcApi erases transport types to General strings. A healthy peer's business
// response may legitimately use the same text and must not tear down the stream.
#[test]
fn application_error_that_resembles_transport_preserves_healthy_session() {
    let server = Server::start();
    let rpc = DirectRpc::new(&server.address).unwrap();
    rpc.call("getInfo", &json!({})).unwrap();
    server.error_once("RPC request timeout");
    assert!(rpc.call("getInfo", &json!({})).is_err());
    rpc.call("getInfo", &json!({})).unwrap();
    server.assert_sessions(1, 1);
}

// Include the production ownership component to exercise explicit retirement
// deterministically, without injecting hooks into DirectRpc or waiting 30s.
#[path = "../src/chain/rpc_session.rs"]
mod sessions;

// Catches premature disconnect during retirement and an old caller evicting a
// replacement. The delayed request uses the real pinned SDK and wire stream.
#[test]
fn retired_session_survives_its_inflight_call_and_cannot_evict_replacement() {
    use kaspa_rpc_core::api::rpc::RpcApi;
    let server = Server::start();
    let runtime = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap(),
    );
    let sessions = sessions::Sessions::default();
    let old = sessions
        .acquire(
            &runtime,
            &server.address,
            std::time::Instant::now() + std::time::Duration::from_secs(30),
        )
        .unwrap();
    std::thread::scope(|scope| {
        let lease = old.clone();
        let delayed_runtime = runtime.clone();
        let delayed = scope.spawn(move || delayed_runtime.block_on(lease.client.get_sink()));
        server.wait_pending(1);
        sessions.retire(&old).unwrap();
        let current = sessions
            .acquire(
                &runtime,
                &server.address,
                std::time::Instant::now() + std::time::Duration::from_secs(30),
            )
            .unwrap();
        server.assert_sessions(2, 2);
        // A late error still carries the old lease; its retirement is harmless.
        sessions.retire(&old).unwrap();
        let reused = sessions
            .acquire(
                &runtime,
                &server.address,
                std::time::Instant::now() + std::time::Duration::from_secs(30),
            )
            .unwrap();
        assert!(Arc::ptr_eq(&current, &reused));
        drop(reused);
        drop(old);
        server.assert_sessions(2, 2);
        server.respond_sink();
        assert_eq!(
            delayed.join().unwrap().unwrap().sink.to_string(),
            "11".repeat(32)
        );
        // Last old lease explicitly awaits disconnect, closing its healthy wire
        // stream even though SDK background tasks retain their own internal Arcs.
        server.assert_sessions(2, 1);
        runtime.block_on(current.client.get_info()).unwrap();
        drop(current);
    });
    drop(sessions);
    server.assert_sessions(2, 0);
}

// Catches a queued call receiving a fresh connection budget after its existing
// operation deadline has already expired. No socket may be opened in that case.
#[test]
fn expired_session_deadline_never_opens_a_connection() {
    let server = Server::start();
    let runtime = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap(),
    );
    let sessions = sessions::Sessions::default();
    let result = sessions.acquire(&runtime, &server.address, std::time::Instant::now());
    assert!(
        result.is_err(),
        "expired RPC budget must fail before connecting"
    );
    server.assert_sessions(0, 0);
}
