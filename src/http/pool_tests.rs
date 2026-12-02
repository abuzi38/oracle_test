use super::*;
#[test]
fn pinned_client_cache_is_bounded_normalizes_address_order_and_rechecks_safety() {
    let transport = PublicHttps::new(2, 2);
    let a: SocketAddr = "8.8.8.8:443".parse().unwrap();
    let b: SocketAddr = "1.1.1.1:443".parse().unwrap();
    let c: SocketAddr = "9.9.9.9:443".parse().unwrap();
    transport.client_for("api.example.com", &[a, b]).unwrap();
    transport.client_for("API.EXAMPLE.COM", &[b, a, a]).unwrap();
    assert_eq!(transport.clients.lock().unwrap().len(), 1);
    transport.client_for("api.example.com", &[c]).unwrap();
    assert_eq!(
        transport.clients.lock().unwrap().len(),
        2,
        "changed public DNS set needs its own pinned client"
    );
    transport.client_for("other.example.com", &[a]).unwrap();
    let entries = transport.clients.lock().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(
        !entries
            .iter()
            .any(|(key, _)| key.0 == "api.example.com" && key.1.len() == 2)
    );
    drop(entries);
    assert_eq!(
        transport
            .client_for("api.example.com", &[a, "127.0.0.1:443".parse().unwrap()])
            .err()
            .unwrap()
            .0,
        "unsafe_address"
    );
    assert_eq!(transport.clients.lock().unwrap().len(), 2);
}
#[test]
fn deadlines_are_request_local_when_reusing_a_pinned_client() {
    let transport = PublicHttps::new(1, 1);
    let answer = "8.8.8.8:443".parse().unwrap();
    let client = transport.client_for("api.example.com", &[answer]).unwrap();
    let first = client
        .get("https://api.example.com")
        .timeout(Duration::from_millis(10))
        .build()
        .unwrap();
    assert_eq!(first.timeout(), Some(&Duration::from_millis(10)));
    let second = transport
        .client_for("api.example.com", &[answer])
        .unwrap()
        .get("https://api.example.com")
        .timeout(Duration::from_millis(500))
        .build()
        .unwrap();
    assert_eq!(second.timeout(), Some(&Duration::from_millis(500)));
    assert!(second.headers().get("Cookie").is_none());
    assert!(second.headers().get("Authorization").is_none());
}
