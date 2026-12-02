use super::*;
#[test]
fn rejects_non_public_and_mixed_answers() {
    for s in [
        "127.0.0.1",
        "10.2.3.4",
        "100.64.0.1",
        "169.254.169.254",
        "192.168.1.1",
        "198.18.0.1",
        "203.0.113.1",
        "224.0.0.1",
        "::1",
        "fc00::1",
        "fe80::1",
        "ff02::1",
        "::ffff:192.168.1.1",
        "2001:db8::1",
    ] {
        assert!(!is_public_address(s.parse().unwrap()), "{s}");
    }
    assert!(is_public_address("8.8.8.8".parse().unwrap()));
    assert!(is_public_address("2606:4700:4700::1111".parse().unwrap()));
    assert!(
        validate_answers(&[
            "8.8.8.8:443".parse().unwrap(),
            "127.0.0.1:443".parse().unwrap()
        ])
        .is_err()
    );
}
#[test]
fn rejects_unsafe_urls() {
    for url in [
        "http://example.com",
        "https://example.com:8443",
        "https://a:b@example.com/",
        "https://example.com/#a",
        "https://localhost/",
        "https://metadata.google.internal/",
        "https://127.1/",
        "https://[::1]/",
        "https://example.com/\n",
    ] {
        assert!(validate_destination(url).is_err(), "{url}");
    }
    assert!(validate_destination("https://example.com/path?x=1").is_ok());
}
#[test]
fn cookies_are_host_path_scoped_and_bounded() {
    let mut h = reqwest::header::HeaderMap::new();
    h.append(
        "set-cookie",
        "sid=hello; Path=/foo; Secure".parse().unwrap(),
    );
    h.append("set-cookie", "evil=bad; Domain=other.com".parse().unwrap());
    let mut jar = Cookies::default();
    jar.receive(&h, "example.com", "/foo/start");
    assert_eq!(jar.header("example.com", "/foo/next", ""), "sid=hello");
    assert_eq!(jar.header("example.com", "/foobar", ""), "");
    assert_eq!(jar.header("other.com", "/foo/next", ""), "");
    assert_eq!(jar.header("example.com", "/foo", "sid=local"), "sid=local");
}
#[test]
fn redirect_policy_prevents_cross_origin_secrets_and_post_body_leaks() {
    let mut request = Request {
        url: Url::parse("https://example.com/start").unwrap(),
        headers: vec![
            ("X-Account".into(), "private".into()),
            ("Accept".into(), "*/*".into()),
            ("Content-Type".into(), "text/plain".into()),
        ],
        method: "POST".into(),
        body: Some(b"sensitive".to_vec()),
        authenticated: true,
        limit: 4096,
    };
    let target = Url::parse("https://other.example.com/next").unwrap();
    assert_eq!(
        advance_redirect(&mut request, &mut Cookies::default(), target.clone(), 302)
            .unwrap_err()
            .0,
        "credential_redirect_denied"
    );
    request.authenticated = false;
    assert_eq!(
        advance_redirect(&mut request, &mut Cookies::default(), target.clone(), 307)
            .unwrap_err()
            .0,
        "body_redirect_denied"
    );
    advance_redirect(&mut request, &mut Cookies::default(), target, 302).unwrap();
    assert_eq!(request.method, "GET");
    assert!(request.body.is_none());
    assert_eq!(request.headers, vec![("Accept".into(), "*/*".into())]);
}
#[test]
fn slots_enforce_deadline() {
    let slots = Arc::new(Slots::new(1));
    let _guard = slots
        .acquire_cancellable(
            Instant::now() + Duration::from_secs(1),
            &super::super::Cancellation::default(),
        )
        .unwrap();
    assert!(
        slots
            .acquire_cancellable(
                Instant::now() + Duration::from_millis(5),
                &super::super::Cancellation::default()
            )
            .is_err()
    );
}
