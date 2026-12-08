use super::*;
/// Strict JSON parser rejects duplicate keys recursively, including inside responses.
pub fn loads(raw: &[u8]) -> Result<Value> {
    struct Strict(Value);
    impl<'de> Deserialize<'de> for Strict {
        fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
            struct V;
            impl<'de> Visitor<'de> for V {
                type Value = Strict;
                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    f.write_str("JSON value")
                }
                fn visit_bool<E: Error>(self, v: bool) -> std::result::Result<Strict, E> {
                    Ok(Strict(json!(v)))
                }
                fn visit_i64<E: Error>(self, v: i64) -> std::result::Result<Strict, E> {
                    Ok(Strict(json!(v)))
                }
                fn visit_u64<E: Error>(self, v: u64) -> std::result::Result<Strict, E> {
                    Ok(Strict(json!(v)))
                }
                fn visit_f64<E: Error>(self, v: f64) -> std::result::Result<Strict, E> {
                    Ok(Strict(json!(v)))
                }
                fn visit_str<E: Error>(self, v: &str) -> std::result::Result<Strict, E> {
                    Ok(Strict(json!(v)))
                }
                fn visit_string<E: Error>(self, v: String) -> std::result::Result<Strict, E> {
                    Ok(Strict(json!(v)))
                }
                fn visit_unit<E: Error>(self) -> std::result::Result<Strict, E> {
                    Ok(Strict(Value::Null))
                }
                fn visit_none<E: Error>(self) -> std::result::Result<Strict, E> {
                    Ok(Strict(Value::Null))
                }
                fn visit_seq<A: SeqAccess<'de>>(
                    self,
                    mut a: A,
                ) -> std::result::Result<Strict, A::Error> {
                    let mut out = vec![];
                    while let Some(v) = a.next_element::<Strict>()? {
                        out.push(v.0)
                    }
                    Ok(Strict(Value::Array(out)))
                }
                fn visit_map<A: MapAccess<'de>>(
                    self,
                    mut a: A,
                ) -> std::result::Result<Strict, A::Error> {
                    let mut out = serde_json::Map::new();
                    while let Some(k) = a.next_key::<String>()? {
                        if out.contains_key(&k) {
                            return Err(A::Error::custom("duplicate JSON key"));
                        }
                        out.insert(k, a.next_value::<Strict>()?.0);
                    }
                    Ok(Strict(Value::Object(out)))
                }
            }
            d.deserialize_any(V)
        }
    }
    let mut d = serde_json::Deserializer::from_slice(raw);
    let _ = Strict::deserialize(&mut d)?;
    d.end()?;
    Ok(serde_json::from_slice(raw)?)
}
pub fn canonical(v: &Value) -> Result<Vec<u8>> {
    fn write(v: &Value, d: usize, out: &mut Vec<u8>) -> Result<()> {
        ensure!(d <= 32, "JSON nesting limit");
        match v {
            Value::Object(m) => {
                out.push(b'{');
                let mut keys: Vec<_> = m.keys().collect();
                keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
                for (i, k) in keys.into_iter().enumerate() {
                    if i > 0 {
                        out.push(b',')
                    }
                    out.extend(serde_json::to_vec(k)?);
                    out.push(b':');
                    write(&m[k], d + 1, out)?;
                }
                out.push(b'}');
            }
            Value::Array(a) => {
                out.push(b'[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(b',')
                    }
                    write(x, d + 1, out)?;
                }
                out.push(b']');
            }
            Value::Number(n) => {
                ensure!(
                    n.as_i64()
                        .map(|x| x.unsigned_abs() <= MAX_SAFE)
                        .or_else(|| n.as_u64().map(|x| x <= MAX_SAFE))
                        .unwrap_or(false),
                    "manifest floats or unsafe integers forbidden"
                );
                let encoded = n
                    .as_i64()
                    .map(|n| n.to_string())
                    .or_else(|| n.as_u64().map(|n| n.to_string()))
                    .context("integral number required")?;
                out.extend(encoded.bytes());
            }
            _ => out.extend(serde_json::to_vec(v)?),
        }
        Ok(())
    }
    let mut out = vec![];
    write(v, 0, &mut out)?;
    Ok(out)
}
pub fn pointer_tokens(p: &str) -> Result<Vec<String>> {
    ensure!(
        p.len() <= 512 && (p.is_empty() || p.starts_with('/')),
        "invalid JSON Pointer"
    );
    if p.is_empty() {
        return Ok(vec![]);
    }
    let parts: Vec<_> = p[1..].split('/').collect();
    ensure!(parts.len() <= 32, "pointer depth");
    parts
        .into_iter()
        .map(|p| {
            let mut chars = p.chars();
            let mut s = String::new();
            while let Some(c) = chars.next() {
                if c == '~' {
                    s.push(match chars.next() {
                        Some('0') => '~',
                        Some('1') => '/',
                        _ => bail!("bad pointer escape"),
                    })
                } else {
                    s.push(c)
                }
            }
            Ok(s)
        })
        .collect()
}
pub fn pointer<'a>(mut v: &'a Value, p: &str) -> Result<&'a Value> {
    for t in pointer_tokens(p)? {
        v = if let Some(a) = v.as_array() {
            ensure!(digits(&t) && t.len() <= 9, "invalid array index");
            a.get(t.parse::<usize>()?)
                .context("array index out of bounds")?
        } else {
            v.as_object()
                .context("pointer traverses scalar")?
                .get(&t)
                .context("missing pointer field")?
        };
    }
    Ok(v)
}

/// Preserve the selected HTTP JSON token, including numeric spelling and escapes.
/// The caller already validates the full document with `loads` for duplicate keys.
pub(crate) fn raw_pointer(response: &[u8], path: &str) -> Result<String> {
    use serde_json::value::RawValue;
    let mut current: Box<RawValue> = serde_json::from_slice(response)?;
    for token in pointer_tokens(path)? {
        current = if current.get().starts_with('[') {
            ensure!(digits(&token) && token.len() <= 9, "invalid array index");
            let values: Vec<Box<RawValue>> = serde_json::from_str(current.get())?;
            values
                .into_iter()
                .nth(token.parse::<usize>()?)
                .context("array index out of bounds")?
        } else {
            let mut values: std::collections::BTreeMap<String, Box<RawValue>> =
                serde_json::from_str(current.get()).context("pointer traverses scalar")?;
            values.remove(&token).context("missing pointer field")?
        };
    }
    validate_json_token(current.get())?;
    Ok(current.get().to_owned())
}

/// JSON is carried inside a string, so manifest/result canonicalization stays integral.
pub(super) fn validate_json_token(token: &str) -> Result<()> {
    ensure!(
        !token.is_empty() && token.len() <= 16384,
        "JSON value size limit"
    );
    loads(token.as_bytes())?;
    let raw: Box<serde_json::value::RawValue> = serde_json::from_str(token)?;
    ensure!(raw.get() == token, "JSON token outer whitespace forbidden");
    Ok(())
}
