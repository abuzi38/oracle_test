//! Public request construction and local credential boundaries.
use super::*;
impl HttpWorker {
    pub(super) fn auth_items(source: &Value) -> Vec<&Value> {
        match source.get("auth") {
            None | Some(Value::Null) => vec![],
            Some(Value::Array(v)) => v.iter().collect(),
            Some(a) => vec![a],
        }
    }
    pub(super) fn prepare(&self, source: &Value) -> std::result::Result<Request, FetchError> {
        let mut url =
            validate_destination(source["url"].as_str().ok_or(FetchError("invalid_source"))?)?;
        let host = url
            .host_str()
            .ok_or(FetchError("invalid_source"))?
            .to_lowercase();
        let mut headers: Vec<(String, String)> = source["headers"]
            .as_object()
            .map(|h| {
                h.iter()
                    .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        if headers.iter().any(|(k, _)| transport_header(k)) {
            return Err(FetchError("unsafe_header"));
        }
        let auths = Self::auth_items(source);
        let mut cookies = vec![];
        for auth in &auths {
            let credential = &self.credentials[auth["ref"].as_str().unwrap_or("")];
            if !credential.is_object() {
                return Err(FetchError("missing_credential"));
            }
            if !credential["hosts"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(&host)))
            {
                return Err(FetchError("credential_host_denied"));
            }
            if credential["public_response"] != true {
                return Err(FetchError("credential_response_not_public"));
            }
            let secret = credential["value"]
                .as_str()
                .filter(|s| !s.is_empty() && s.chars().count() <= 8192)
                .ok_or(FetchError("missing_credential"))?;
            if secret.chars().any(|c| c < ' ' || c == '\u{7f}') {
                return Err(FetchError("invalid_credential"));
            }
            let value = if auth["mode"] == "basic" {
                format!("Basic {}", STANDARD.encode(secret))
            } else {
                format!("{}{}", auth["prefix"].as_str().unwrap_or(""), secret)
            };
            if value.chars().any(|c| c < ' ' || c == '\u{7f}') {
                return Err(FetchError("invalid_credential"));
            }
            let name = auth["name"].as_str().ok_or(FetchError("invalid_source"))?;
            match auth["in"].as_str() {
                Some("header") => {
                    if transport_header(name) {
                        return Err(FetchError("unsafe_header"));
                    }
                    headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
                    headers.push((name.into(), value));
                }
                Some("cookie") => {
                    if value
                        .bytes()
                        .any(|b| !(0x21..=0x7e).contains(&b) || b"\";,\\".contains(&b))
                    {
                        return Err(FetchError("invalid_credential"));
                    }
                    cookies.push(format!("{name}={value}"));
                }
                Some("query") => {
                    url.query_pairs_mut().append_pair(name, &value);
                }
                _ => return Err(FetchError("invalid_source")),
            }
        }
        if !cookies.is_empty() {
            if headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("cookie"))
            {
                return Err(FetchError("unsafe_header"));
            }
            headers.push(("Cookie".into(), cookies.join("; ")));
        }
        headers.push(("Accept-Encoding".into(), "identity".into()));
        for (name, value) in [
            ("Accept", "application/json, application/*+json, */*;q=0.5"),
            (
                "User-Agent",
                concat!("OracleNode/", env!("CARGO_PKG_VERSION")),
            ),
        ] {
            if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name)) {
                headers.push((name.into(), value.into()));
            }
        }
        let post = source["profile"] == "post-json/1";
        if post
            && !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            headers.push(("Content-Type".into(), "application/json".into()));
        }
        Ok(Request {
            url,
            headers,
            method: if post { "POST" } else { "GET" }.into(),
            body: if post {
                Some(source["body"].as_str().unwrap_or("").as_bytes().to_vec())
            } else {
                None
            },
            authenticated: !auths.is_empty(),
            limit: source["limit"].as_u64().unwrap_or(1048576) as usize,
        })
    }
}
fn transport_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host"
            | "content-length"
            | "connection"
            | "transfer-encoding"
            | "te"
            | "trailer"
            | "upgrade"
            | "proxy-authorization"
            | "proxy-connection"
            | "accept-encoding"
            | "expect"
            | "range"
            | "if-range"
    )
}
