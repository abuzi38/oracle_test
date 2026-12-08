use super::*;
const SECRET: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "x-access-token",
    "x-api-key",
    "api-key",
    "apikey",
    "api_key",
    "token",
    "access_token",
    "x-cg-pro-api-key",
    "x-cg-demo-api-key",
    "cookie",
    "set-cookie",
];
const TRANSPORT: &[&str] = &[
    "host",
    "content-length",
    "connection",
    "range",
    "if-range",
    "transfer-encoding",
    "te",
    "trailer",
    "upgrade",
    "proxy-connection",
    "accept-encoding",
    "expect",
];
pub fn public_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(x) => {
            let a = x.octets();
            !(x.is_private()
                || x.is_loopback()
                || x.is_link_local()
                || x.is_broadcast()
                || x.is_documentation()
                || x.is_unspecified()
                || a[0] == 0
                || a[0] >= 224
                || a[0] == 100 && (64..128).contains(&a[1])
                || a[0] == 192 && a[1] == 0 && a[2] == 0 && a[3] != 9 && a[3] != 10
                || a[0] == 198 && (a[1] == 18 || a[1] == 19))
        }
        std::net::IpAddr::V6(x) => {
            if let Some(v4) = x.to_ipv4_mapped() {
                return public_ip(v4.into());
            }
            let a = x.segments();
            // IANA special-purpose ranges must never become SSRF targets.
            let exception = (a[0] == 0x2001
                && a[1] == 1
                && a[2..7].iter().all(|v| *v == 0)
                && (a[7] == 1 || a[7] == 2))
                || a[0] == 0x2001 && a[1] == 3
                || a[0] == 0x2001 && a[1] == 4 && a[2] == 0x112
                || a[0] == 0x2001 && (a[1] & 0xfff0 == 0x20 || a[1] & 0xfff0 == 0x30);
            !x.is_loopback()
                && !x.is_unspecified()
                && (a[0] & 0xfe00) != 0xfc00
                && (a[0] & 0xffc0) != 0xfe80
                && (a[0] & 0xff00) != 0xff00
                && !(a[0] == 0x2001 && a[1] == 0xdb8)
                && !(a[0] == 0x64 && a[1] == 0xff9b && a[2] == 1)
                && !(a[0] == 0x100 && a[1..4].iter().all(|v| *v == 0))
                && !(a[0] == 0x2001 && a[1] < 0x200 && !exception)
                && a[0] != 0x2002
                && !(a[0] == 0x3fff && a[1] & 0xf000 == 0)
        }
    }
}
pub fn validate_url(s: &str) -> Result<url::Url> {
    ensure!(
        s.len() <= 2048 && !s.chars().any(|c| c.is_whitespace() || c < ' '),
        "unsafe URL characters"
    );
    let u = url::Url::parse(s)?;
    ensure!(
        u.scheme() == "https"
            && u.port_or_known_default() == Some(443)
            && u.username().is_empty()
            && u.password().is_none()
            && u.fragment().is_none(),
        "public HTTPS port 443 required"
    );
    let h = u
        .host_str()
        .context("hostname required")?
        .trim_end_matches('.')
        .trim_matches(['[', ']'])
        .to_lowercase();
    ensure!(
        !["localhost", "metadata.google.internal"].contains(&h.as_str())
            && ![".localhost", ".local", ".internal"]
                .iter()
                .any(|s| h.ends_with(s)),
        "internal hostname"
    );
    if let Ok(ip) = h.parse() {
        ensure!(public_ip(ip), "nonpublic IP address")
    } else {
        ensure!(h.contains('.'), "fully qualified hostname required")
    };
    ensure!(
        !u.query_pairs()
            .any(|(k, _)| SECRET.contains(&k.to_lowercase().as_str())),
        "credential URL parameter"
    );
    Ok(u)
}
fn check(c: &Value) -> Result<()> {
    fields(c, &["path", "eq"], &[])?;
    pointer_tokens(text(&c["path"], 512, true)?)?;
    canonical(&c["eq"])?;
    Ok(())
}
fn selector(s: &Value) -> Result<()> {
    fields(s, &["kind", "path"], &[])?;
    ensure!(s["kind"] == "pointer", "JSON pointer selector required");
    pointer_tokens(text(&s["path"], 512, true)?)?;
    Ok(())
}
fn token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"!#$%&'*+.^_`|~-".contains(&c))
}
pub fn source_validate(s: &Value) -> Result<()> {
    fields(
        s,
        &["url", "select", "as", "stamp"],
        &[
            "profile", "headers", "body", "auth", "checks", "timeout", "limit", "tries",
        ],
    )?;
    for k in ["profile"] {
        if let Some(v) = s.get(k) {
            text(v, 80, false)?;
        }
    }
    let u = validate_url(text(&s["url"], 2048, false)?)?;
    let profile = s["profile"].as_str().unwrap_or("get-json/1");
    ensure!(
        ["get-json/1", "post-json/1"].contains(&profile),
        "request profile"
    );
    if profile == "post-json/1" {
        loads(text(&s["body"], 4096, false)?.as_bytes())?;
    } else {
        ensure!(s.get("body").is_none(), "GET body forbidden")
    };
    let mut headers = HashSet::new();
    if let Some(h) = s.get("headers") {
        let h = h.as_object().context("headers object")?;
        ensure!(h.len() <= 16, "header limit");
        for (k, v) in h {
            let n = k.to_lowercase();
            ensure!(
                k.len() <= 128
                    && token(k)
                    && !SECRET.contains(&n.as_str())
                    && !TRANSPORT.contains(&n.as_str())
                    && headers.insert(n),
                "unsafe header"
            );
            ensure!(
                !text(v, 1024, true)?.chars().any(|c| c < ' ' || c == '\x7f'),
                "header control character"
            );
        }
    }
    if let Some(auth) = s.get("auth") {
        let one;
        let entries = if let Some(a) = auth.as_array() {
            a
        } else {
            one = vec![auth.clone()];
            &one
        };
        ensure!((1..=8).contains(&entries.len()), "credential count");
        let mut query: HashSet<String> = u.query_pairs().map(|(k, _)| k.into_owned()).collect();
        let mut cookies = HashSet::new();
        for a in entries {
            fields(a, &["ref", "in", "name"], &["prefix", "mode"])?;
            text(&a["ref"], 80, false)?;
            let name = text(&a["name"], 128, false)?;
            ensure!(
                name.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
                "auth name"
            );
            if let Some(v) = a.get("mode") {
                text(v, 80, false)?;
            }
            let mode = a["mode"].as_str().unwrap_or("plain");
            ensure!(["plain", "basic"].contains(&mode), "auth mode");
            let place = a["in"].as_str().unwrap_or("");
            ensure!(
                mode != "basic"
                    || (place == "header"
                        && name.eq_ignore_ascii_case("authorization")
                        && a.get("prefix").is_none()),
                "basic auth placement"
            );
            match place {
                "header" => {
                    let n = name.to_lowercase();
                    ensure!(
                        !TRANSPORT.contains(&n.as_str())
                            && n != "proxy-authorization"
                            && (n != "cookie" || cookies.is_empty())
                            && headers.insert(n),
                        "auth header conflict"
                    )
                }
                "query" => ensure!(query.insert(name.to_owned()), "auth query conflict"),
                "cookie" => ensure!(
                    !headers.contains("cookie") && cookies.insert(name.to_owned()),
                    "auth cookie conflict"
                ),
                _ => bail!("auth placement"),
            };
            if let Some(p) = a.get("prefix") {
                ensure!(
                    !text(p, 64, true)?.chars().any(|c| c < ' ' || c == '\x7f'),
                    "auth prefix control"
                );
            }
        }
    }
    selector(&s["select"])?;
    ensure!(s["as"] == "json", "exact JSON source required");
    if !s["stamp"].is_null() {
        let t = &s["stamp"];
        fields(t, &["path", "format"], &["scope", "max_days"])?;
        pointer_tokens(text(&t["path"], 512, true)?)?;
        ensure!(
            ["s", "ms", "rfc3339", "date"].contains(&t["format"].as_str().unwrap_or("")),
            "timestamp format"
        );
        if let Some(v) = t.get("scope") {
            text(v, 80, false)?;
        }
        let scope = t["scope"].as_str().unwrap_or("root");
        ensure!(scope == "root", "stamp scope");
        if let Some(d) = t.get("max_days") {
            ensure!(t["format"] == "date", "max_days only for date");
            integer(d, 0, 366)?;
        }
    }
    let checks = s
        .get("checks")
        .map(|v| v.as_array().context("checks array"))
        .transpose()?;
    if let Some(a) = checks {
        ensure!(a.len() <= 16, "checks limit");
        for c in a {
            check(c)?
        }
    }
    for (k, d, hi) in [
        ("timeout", 10000, 30000),
        ("limit", 1048576, 4194304),
        ("tries", 1, 3),
    ] {
        integer(s.get(k).unwrap_or(&json!(d)), 1, hi)?;
    }
    Ok(())
}
pub fn validate(_j: &Value) -> Result<()> {
    anyhow::bail!("legacy paid/V4 job wire profile removed; use the pinned Fifty2 manifest")
}
/// Internal synthetic collection metadata; never an OJOB wire manifest.
pub(crate) fn validate_collection(j: &Value) -> Result<()> {
    validate_with_limit(j, 16384)
}
fn validate_with_limit(j: &Value, max_bytes: usize) -> Result<()> {
    integer(&j["v"], 2, 2)?;
    fields(
        j,
        &[
            "v", "profile", "name", "net", "owner", "time", "output", "sources", "nonce", "policy",
        ],
        &[],
    )?;
    ensure!(
        j["profile"] == "oracle-http-collection/1" && j["net"] == "kaspa-mainnet",
        "internal collection profile required"
    );
    ensure!(
        j["output"] == json!({"type":"json","unit":"value"}),
        "exact JSON source values required"
    );
    ensure!(
        hex32(&j["nonce"])? != "0".repeat(64),
        "nonzero nonce required"
    );
    text(&j["name"], 80, false)?;
    ensure!(
        text(&j["net"], 64, false)?
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
        "network identifier"
    );
    secp256k1::XOnlyPublicKey::from_str(hex32(&j["owner"])?)?;
    let t = &j["time"];
    fields(
        t,
        &["start", "end", "step"],
        &["window", "deadline", "age", "future"],
    )?;
    let start = integer(&t["start"], 500000000, 4000000000)?;
    let end = integer(&t["end"], start + 1, 4000000000)?;
    let step = integer(&t["step"], 1, 31536000)?;
    let window = integer(t.get("window").unwrap_or(&json!(step.min(60))), 1, step)?;
    let deadline = integer(t.get("deadline").unwrap_or(&json!(step.min(120))), 1, step)?;
    ensure!(window <= deadline, "window after deadline");
    integer(t.get("age").unwrap_or(&json!(step)), 0, 31536000)?;
    integer(t.get("future").unwrap_or(&json!(0)), 0, 300)?;
    fields(&j["output"], &["type", "unit"], &[])?;
    let sources = j["sources"].as_array().context("sources array")?;
    ensure!((1..=3).contains(&sources.len()), "one to three sources");
    let mut unique = HashSet::new();
    for s in sources {
        source_validate(s)?;
        ensure!(unique.insert(canonical(s)?), "duplicate source");
    }
    fields(&j["policy"], &["min", "aggregate", "fresh"], &[])?;
    ensure!(step >= end - start, "exactly one query required");
    ensure!(
        j["policy"] == json!({"min":sources.len(),"aggregate":"none","fresh":false}),
        "independent JSON sources required"
    );
    ensure!(
        sources
            .iter()
            .all(|source| source["as"] == "json" && source["select"]["kind"] == "pointer"),
        "JSON field selection required"
    );
    ensure!(canonical(j)?.len() <= max_bytes, "manifest profile limit");
    Ok(())
}
