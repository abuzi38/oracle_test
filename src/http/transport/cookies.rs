use super::*;
#[derive(Clone)]
struct Cookie {
    host: String,
    path: String,
    name: String,
    pair: String,
    expiry: Option<SystemTime>,
}
#[derive(Default)]
pub(super) struct Cookies(Vec<Cookie>);
impl Cookies {
    pub(super) fn receive(&mut self, headers: &reqwest::header::HeaderMap, host: &str, path: &str) {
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
    pub(super) fn header(&self, host: &str, path: &str, existing: &str) -> String {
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
