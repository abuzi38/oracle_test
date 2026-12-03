mod cancellable;
mod cookies;
use cookies::Cookies;
use reqwest::{Client, redirect::Policy};
use std::{
    collections::VecDeque,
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
    fn fetch_cancellable(
        &self,
        request: Request,
        deadline: Instant,
        cancellation: &super::Cancellation,
    ) -> FetchResult<Response> {
        if cancellation.is_cancelled() {
            return Err(FetchError("cancelled"));
        }
        let response = self.fetch(request, deadline);
        if cancellation.is_cancelled() {
            Err(FetchError("cancelled"))
        } else {
            response
        }
    }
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
fn resolve(
    slots: &Arc<Slots>,
    host: &str,
    deadline: Instant,
    cancellation: &super::Cancellation,
) -> FetchResult<Vec<SocketAddr>> {
    if cancellation.is_cancelled() {
        return Err(FetchError("cancelled"));
    }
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
    let answers = loop {
        if cancellation.is_cancelled() {
            return Err(FetchError("cancelled"));
        }
        let wait = remaining(deadline)
            .map_err(|_| FetchError("dns_timeout"))?
            .min(Duration::from_millis(20));
        match rx.recv_timeout(wait) {
            Ok(result) => break result.map_err(|_| FetchError("dns_failure"))?,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => return Err(FetchError("dns_failure")),
        }
    };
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
    fn fetch(&self, request: Request, deadline: Instant) -> FetchResult<Response> {
        self.fetch_cancellable(request, deadline, &super::Cancellation::default())
    }
    fn fetch_cancellable(
        &self,
        mut request: Request,
        deadline: Instant,
        cancellation: &super::Cancellation,
    ) -> FetchResult<Response> {
        let mut cookies = Cookies::default();
        for hop in 0..6 {
            request.url = validate_destination(request.url.as_str())?;
            let host = request
                .url
                .host_str()
                .ok_or(FetchError("unsafe_address"))?
                .trim_matches(['[', ']'])
                .to_ascii_lowercase();
            let answers = resolve(&self.dns_slots, &host, deadline, cancellation)?;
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
            let mut response =
                cancellable::run(builder.send(), deadline, cancellation)?.map_err(|e| {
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
            loop {
                let chunk = cancellable::run(response.chunk(), deadline, cancellation)?.map_err(
                    |error| {
                        if error.is_timeout() {
                            FetchError("timeout")
                        } else {
                            FetchError("truncated_response")
                        }
                    },
                )?;
                let Some(chunk) = chunk else {
                    break;
                };
                if chunk.len() > request.limit.saturating_sub(bytes.len()) {
                    return Err(FetchError("response_limit"));
                }
                bytes.extend_from_slice(&chunk);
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
