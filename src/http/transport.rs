use reqwest::{blocking::Client, redirect::Policy};
use std::{
    collections::VecDeque,
    io::Read,
    net::{IpAddr, SocketAddr, ToSocketAddrs},
    sync::{Arc, Condvar, Mutex, mpsc},
    time::{Duration, Instant, SystemTime},
};
use url::Url;
#[derive(Debug, Clone, Copy)]
pub struct FetchError(pub &'static str);
impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for FetchError {}
pub(crate) type FetchResult<T> = std::result::Result<T, FetchError>;
pub(crate) struct Slots {
    used: Mutex<usize>,
    available: Condvar,
    maximum: usize,
}
pub(crate) struct Slot(Arc<Slots>);
impl Slots {
    pub const fn new(maximum: usize) -> Self {
        Self {
            used: Mutex::new(0),
            available: Condvar::new(),
            maximum,
        }
    }
    pub fn acquire_cancellable(
        self: &Arc<Self>,
        deadline: Instant,
        cancellation: &super::Cancellation,
    ) -> FetchResult<Slot> {
        let mut n = self.used.lock().map_err(|_| FetchError("fetch_failed"))?;
        loop {
            if cancellation.is_cancelled() {
                return Err(FetchError("cancelled"));
            }
            let remaining = remaining(deadline)?.min(Duration::from_millis(20));
            if *n < self.maximum {
                *n += 1;
                return Ok(Slot(self.clone()));
            }
            let (next, _) = self
                .available
                .wait_timeout(n, remaining)
                .map_err(|_| FetchError("fetch_failed"))?;
            n = next;
        }
    }
    fn try_acquire(self: &Arc<Self>) -> FetchResult<Slot> {
        let mut n = self.used.lock().map_err(|_| FetchError("dns_failure"))?;
        if *n >= self.maximum {
            return Err(FetchError("dns_busy"));
        }
        *n += 1;
        Ok(Slot(self.clone()))
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        if let Ok(mut n) = self.0.used.lock() {
            *n -= 1;
            self.0.available.notify_one();
        }
    }
}
fn remaining(deadline: Instant) -> FetchResult<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or(FetchError("timeout"))
}
#[derive(Clone)]
pub(crate) struct Request {
    pub url: Url,
    pub headers: Vec<(String, String)>,
    pub method: String,
    pub body: Option<Vec<u8>>,
    pub authenticated: bool,
    pub limit: usize,
}
pub(crate) struct Response {
    pub bytes: Vec<u8>,
    pub encoding: String,
}
pub(crate) trait Transport: Send + Sync {
    fn fetch(&self, request: Request, deadline: Instant) -> FetchResult<Response>;
}
type ClientKey = (String, Vec<SocketAddr>);
pub(crate) struct PublicHttps {
    dns_slots: Arc<Slots>,
    clients: Mutex<VecDeque<(ClientKey, Client)>>,
    client_limit: usize,
}
impl PublicHttps {
    pub fn new(dns_concurrency: usize, concurrency: usize) -> Self {
        Self {
            dns_slots: Arc::new(Slots::new(dns_concurrency)),
            clients: Mutex::new(VecDeque::new()),
            client_limit: concurrency,
        }
    }
    /// Cache only transport policy and freshly verified pinned addresses. Headers,
    /// credentials, cookies, and request deadlines never become client defaults.
    fn client_for(&self, host: &str, answers: &[SocketAddr]) -> FetchResult<Client> {
        validate_answers(answers)?;
        if answers.is_empty() {
            return Err(FetchError("dns_failure"));
        }
        let mut canonical = answers.to_vec();
        canonical.sort();
        canonical.dedup();
        let key = (host.to_ascii_lowercase(), canonical);
        {
            let mut entries = self
                .clients
                .lock()
                .map_err(|_| FetchError("fetch_failed"))?;
            if let Some(index) = entries.iter().position(|(candidate, _)| candidate == &key) {
                let entry = entries.remove(index).ok_or(FetchError("fetch_failed"))?;
                let client = entry.1.clone();
                entries.push_back(entry);
                return Ok(client);
            }
        }
        let client = Client::builder()
            .https_only(true)
            .no_proxy()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(2))
            .resolve_to_addrs(host, &key.1)
            .build()
            .map_err(|_| FetchError("fetch_failed"))?;
        let mut entries = self
            .clients
            .lock()
            .map_err(|_| FetchError("fetch_failed"))?;
        if let Some((_, existing)) = entries.iter().find(|(candidate, _)| candidate == &key) {
            return Ok(existing.clone());
        }
        if entries.len() >= self.client_limit {
            entries.pop_front();
        }
        entries.push_back((key, client.clone()));
        Ok(client)
    }
}
/// Reject non-global, multicast, special-use and IPv4-mapped private destinations.
pub fn is_public_address(ip: IpAddr) -> bool {
    crate::protocol::public_ip(ip)
}

pub fn validate_destination(input: &str) -> FetchResult<Url> {
    if input.len() > 2048
        || input
            .chars()
            .any(|c| c.is_whitespace() || c < ' ' || c == '\u{7f}')
    {
        return Err(FetchError("unsafe_redirect"));
    }
    let url = Url::parse(input).map_err(|_| FetchError("unsafe_redirect"))?;
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(FetchError("unsafe_redirect"));
    }
    let host = url
        .host_str()
        .ok_or(FetchError("unsafe_redirect"))?
        .trim_end_matches('.')
        .to_lowercase();
    if host == "localhost"
        || host == "metadata.google.internal"
        || [".localhost", ".local", ".internal"]
            .iter()
            .any(|s| host.ends_with(s))
    {
        return Err(FetchError("unsafe_address"));
    }
    if let Some(ip) = url.host().and_then(|h| match h {
        url::Host::Ipv4(i) => Some(IpAddr::V4(i)),
        url::Host::Ipv6(i) => Some(IpAddr::V6(i)),
        _ => None,
    }) {
        if !is_public_address(ip) {
            return Err(FetchError("unsafe_address"));
        }
    } else if !host.contains('.') {
        return Err(FetchError("unsafe_address"));
    }
    Ok(url)
}
fn resolve(slots: &Arc<Slots>, host: &str, deadline: Instant) -> FetchResult<Vec<SocketAddr>> {
    let slot = slots.try_acquire()?;
    let (tx, rx) = mpsc::sync_channel(1);
    let owned = host.to_owned();
    std::thread::Builder::new()
        .name("oracle-dns".into())
        .spawn(move || {
            let _slot = slot;
            let result = (owned.as_str(), 443)
                .to_socket_addrs()
                .map(|v| v.collect::<Vec<_>>());
            let _ = tx.send(result);
        })
        .map_err(|_| FetchError("dns_busy"))?;
    let answers = rx
        .recv_timeout(remaining(deadline)?)
        .map_err(|_| FetchError("dns_timeout"))?
        .map_err(|_| FetchError("dns_failure"))?;
    if answers.is_empty() {
        return Err(FetchError("dns_failure"));
    }
    validate_answers(&answers)?;
    let mut unique = vec![];
    for a in answers {
        if !unique.contains(&a) {
            unique.push(a);
        }
    }
    // Preserve one IPv4 and one IPv6 option before bounding the candidate list.
    if let Some(i) = unique
        .iter()
        .position(|a| a.is_ipv4() != unique[0].is_ipv4())
    {
        let other = unique.remove(i);
        unique.insert(1, other);
    }
    unique.truncate(8);
    Ok(unique)
}
fn validate_answers(answers: &[SocketAddr]) -> FetchResult<()> {
    if answers.iter().any(|a| !is_public_address(a.ip())) {
        return Err(FetchError("unsafe_address"));
    }
    Ok(())
}
#[derive(Clone)]
struct Cookie {
    host: String,
    path: String,
    name: String,
    pair: String,
    expiry: Option<SystemTime>,
}
#[derive(Default)]
struct Cookies(Vec<Cookie>);
impl Cookies {
    fn receive(&mut self, headers: &reqwest::header::HeaderMap, host: &str, path: &str) {
        for header in headers.get_all(reqwest::header::SET_COOKIE) {
            let Ok(text) = header.to_str() else { continue };
            if text.len() > 4096 || !text.bytes().all(|b| (32..=126).contains(&b)) {
                continue;
            }
            let mut fields = text.split(';');
            let Some(pair) = fields.next().map(str::trim) else {
                continue;
            };
            let Some((name, value)) = pair.split_once('=') else {
                continue;
            };
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
                || value.contains(';')
            {
                continue;
            }
            let mut cookie = Cookie {
                host: host.to_ascii_lowercase(),
                path: path
                    .rsplit_once('/')
                    .map(|(a, _)| if a.is_empty() { "/" } else { a })
                    .unwrap_or("/")
                    .into(),
                name: name.into(),
                pair: pair.into(),
                expiry: None,
            };
            let mut valid = true;
            let mut max_age = None;
            for item in fields {
                let (key, val) = item.trim().split_once('=').unwrap_or((item.trim(), ""));
                match key.to_ascii_lowercase().as_str() {
                    "domain" => {
                        if !val.trim_start_matches('.').eq_ignore_ascii_case(host) {
                            valid = false;
                        }
                    }
                    "path" => {
                        if val.starts_with('/') {
                            cookie.path = val.into();
                        }
                    }
                    "max-age" => match val.parse::<i64>() {
                        Ok(n) => max_age = Some(n),
                        Err(_) => valid = false,
                    },
                    "expires" => match httpdate::parse_http_date(val) {
                        Ok(t) => cookie.expiry = Some(t),
                        Err(_) => valid = false,
                    },
                    _ => {}
                }
            }
            if !valid {
                continue;
            }
            if let Some(age) = max_age {
                cookie.expiry = Some(if age <= 0 {
                    SystemTime::UNIX_EPOCH
                } else {
                    SystemTime::now()
                        .checked_add(Duration::from_secs(age as u64))
                        .unwrap_or(SystemTime::now())
                });
            }
            let same = |c: &Cookie| {
                c.host == cookie.host && c.path == cookie.path && c.name == cookie.name
            };
            if cookie.expiry.is_some_and(|t| t <= SystemTime::now()) {
                self.0.retain(|c| !same(c));
                continue;
            }
            let count = self.0.iter().filter(|c| !same(c)).count() + 1;
            let size = self
                .0
                .iter()
                .filter(|c| !same(c))
                .map(|c| c.host.len() + c.path.len() + c.pair.len())
                .sum::<usize>()
                + cookie.host.len()
                + cookie.path.len()
                + cookie.pair.len();
            if count <= 32 && size <= 16384 {
                self.0.retain(|c| !same(c));
                self.0.push(cookie);
            }
        }
    }
    fn header(&self, host: &str, path: &str, existing: &str) -> String {
        let mut cookies: Vec<_> = self
            .0
            .iter()
            .filter(|c| {
                c.host.eq_ignore_ascii_case(host)
                    && (path == c.path
                        || (path.starts_with(&c.path)
                            && (c.path.ends_with('/') || path[c.path.len()..].starts_with('/'))))
                    && c.expiry.is_none_or(|t| t > SystemTime::now())
            })
            .collect();
        cookies.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
        let names: Vec<_> = existing
            .split(';')
            .filter_map(|s| s.trim().split_once('=').map(|x| x.0))
            .collect();
        let mut parts = vec![];
        if !existing.is_empty() {
            parts.push(existing.to_owned());
        }
        for c in cookies {
            if !names.contains(&c.name.as_str()) {
                parts.push(c.pair.clone());
            }
        }
        parts.join("; ")
    }
}
fn valid_encoding(value: &str) -> bool {
    value.split(',').all(|part| {
        let token = part.trim_start_matches(' ');
        !token.is_empty()
            && token.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || b"!#$%&'*+.^_`|~-".contains(&b)
            })
    })
}
fn advance_redirect(
    request: &mut Request,
    cookies: &mut Cookies,
    redirected: Url,
    status: u16,
) -> FetchResult<()> {
    if redirected.host_str().map(str::to_ascii_lowercase)
        != request.url.host_str().map(str::to_ascii_lowercase)
    {
        *cookies = Cookies::default();
        if request.authenticated {
            return Err(FetchError("credential_redirect_denied"));
        }
        if request.method == "POST" && matches!(status, 307 | 308) {
            return Err(FetchError("body_redirect_denied"));
        }
        request.headers.retain(|(k, _)| {
            matches!(
                k.to_ascii_lowercase().as_str(),
                "accept" | "accept-encoding" | "user-agent"
            )
        });
    }
    if status == 303 || (matches!(status, 301 | 302) && request.method == "POST") {
        request.method = "GET".into();
        request.body = None;
        request
            .headers
            .retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
    }
    request.url = redirected;
    Ok(())
}
impl Transport for PublicHttps {
    fn fetch(&self, mut request: Request, deadline: Instant) -> FetchResult<Response> {
        let mut cookies = Cookies::default();
        for hop in 0..6 {
            request.url = validate_destination(request.url.as_str())?;
            let host = request
                .url
                .host_str()
                .ok_or(FetchError("unsafe_address"))?
                .trim_matches(['[', ']'])
                .to_ascii_lowercase();
            let answers = resolve(&self.dns_slots, &host, deadline)?;
            let client = self.client_for(&host, &answers)?;
            let mut builder = client
                .request(
                    if request.method == "POST" {
                        reqwest::Method::POST
                    } else {
                        reqwest::Method::GET
                    },
                    request.url.clone(),
                )
                .timeout(remaining(deadline)?);
            let existing = request
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("cookie"))
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            let cookie = cookies.header(&host, request.url.path(), existing);
            for (name, value) in &request.headers {
                if !name.eq_ignore_ascii_case("cookie") {
                    builder = builder.header(name, value);
                }
            }
            if !cookie.is_empty() {
                builder = builder.header("Cookie", cookie);
            }
            if let Some(body) = &request.body {
                builder = builder.body(body.clone());
            }
            let mut response = builder.send().map_err(|e| {
                if e.is_timeout() {
                    FetchError("timeout")
                } else {
                    FetchError("fetch_failed")
                }
            })?;
            let status = response.status().as_u16();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if hop == 5 {
                    return Err(FetchError("redirect_limit"));
                }
                let location = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|s| s.to_str().ok())
                    .ok_or(FetchError("redirect_location"))?;
                if location
                    .chars()
                    .any(|c| c.is_whitespace() || c < ' ' || c == '\u{7f}')
                {
                    return Err(FetchError("unsafe_redirect"));
                }
                let redirected = request
                    .url
                    .join(location)
                    .map_err(|_| FetchError("unsafe_redirect"))?;
                validate_destination(redirected.as_str())?;
                cookies.receive(response.headers(), &host, request.url.path());
                advance_redirect(&mut request, &mut cookies, redirected, status)?;
                continue;
            }
            if status == 206 || !(200..=299).contains(&status) {
                return Err(FetchError("http_status"));
            }
            let encoding = response
                .headers()
                .get(reqwest::header::CONTENT_ENCODING)
                .map(|h| h.to_str().map(str::trim).map(str::to_ascii_lowercase))
                .transpose()
                .map_err(|_| FetchError("content_encoding"))?
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "identity".into());
            if !valid_encoding(&encoding)
                || encoding.len() > 64
                || !encoding.bytes().all(|b| (32..=126).contains(&b))
                || !matches!(encoding.as_str(), "identity" | "gzip" | "deflate")
            {
                return Err(FetchError("content_encoding"));
            }
            let length = match response.headers().get(reqwest::header::CONTENT_LENGTH) {
                Some(v) => {
                    let text = v.to_str().map_err(|_| FetchError("response_limit"))?;
                    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
                        return Err(FetchError("response_limit"));
                    }
                    let n = text
                        .parse::<usize>()
                        .map_err(|_| FetchError("response_limit"))?;
                    if n > request.limit {
                        return Err(FetchError("response_limit"));
                    }
                    Some(n)
                }
                None => None,
            };
            let mut bytes = Vec::new();
            response
                .by_ref()
                .take(request.limit as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| {
                    if Instant::now() >= deadline {
                        FetchError("timeout")
                    } else {
                        FetchError("truncated_response")
                    }
                })?;
            if bytes.len() > request.limit {
                return Err(FetchError("response_limit"));
            }
            if length.is_some_and(|n| n != bytes.len()) {
                return Err(FetchError("truncated_response"));
            }
            remaining(deadline)?;
            return Ok(Response { bytes, encoding });
        }
        Err(FetchError("redirect_limit"))
    }
}
#[cfg(test)]
#[path = "pool_tests.rs"]
mod pool_tests;
#[cfg(test)]
#[path = "transport_tests.rs"]
mod tests;
