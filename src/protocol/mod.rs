//! OJOB wire validation and deterministic extraction. Protocol identifiers are immutable.
use anyhow::{Context, Result, bail, ensure};
use num_bigint::BigInt;
use num_rational::BigRational;
use num_traits::One;
use serde::{
    Deserialize, Deserializer,
    de::{Error, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, fmt, str::FromStr};
pub const MAX_SAFE: u64 = 9007199254740991;
pub fn fields(v: &Value, required: &[&str], optional: &[&str]) -> Result<()> {
    let o = v.as_object().context("object required")?;
    for k in required {
        ensure!(o.contains_key(*k), "missing field {k}");
    }
    for k in o.keys() {
        ensure!(
            required.contains(&k.as_str()) || optional.contains(&k.as_str()),
            "unknown field {k}"
        );
    }
    Ok(())
}
pub fn text(v: &Value, max: usize, empty: bool) -> Result<&str> {
    let s = v.as_str().context("string required")?;
    ensure!(
        (empty || !s.is_empty()) && s.len() <= max,
        "string empty or too long"
    );
    Ok(s)
}
pub fn integer(v: &Value, lo: u64, hi: u64) -> Result<u64> {
    let n = v.as_u64().context("nonnegative integer required")?;
    ensure!(n >= lo && n <= hi, "integer out of bounds");
    Ok(n)
}
pub fn hex32(v: &Value) -> Result<&str> {
    let s = text(v, 64, false)?;
    ensure!(
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "lowercase 32-byte hex required"
    );
    Ok(s)
}
fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|x| x.is_ascii_digit()) && (s == "0" || !s.starts_with('0'))
}
pub fn money(v: &Value) -> Result<u64> {
    let s = text(v, 19, false)?;
    ensure!(digits(s), "canonical amount required");
    let n = s.parse()?;
    ensure!(n <= i64::MAX as u64, "amount overflow");
    Ok(n)
}
pub fn decimal(s: &str) -> Result<BigRational> {
    ensure!(s.len() <= 128 && !s.is_empty(), "decimal magnitude");
    let (neg, t) = if let Some(t) = s.strip_prefix('-') {
        (true, t)
    } else {
        (false, s)
    };
    let p: Vec<_> = t.split('.').collect();
    ensure!(
        p.len() <= 2
            && digits(p[0])
            && (p.len() == 1 || !p[1].is_empty() && p[1].bytes().all(|b| b.is_ascii_digit())),
        "plain decimal string required"
    );
    let scale = if p.len() == 2 { p[1].len() } else { 0 };
    let n = BigInt::from_str(&p.join(""))?;
    Ok(BigRational::new(
        if neg { -n } else { n },
        BigInt::from(10).pow(scale as u32),
    ))
}

mod extraction;
mod json;
mod validation;
mod wire;
pub(crate) use extraction::extract_collection_bytes;
pub use extraction::{extract, extract_bytes, json_equal, rational_string, timestamp};
pub use json::{canonical, loads, pointer, pointer_tokens};
pub(crate) use validation::validate_collection;
pub use validation::{public_ip, source_validate, validate, validate_url};
pub use wire::{decode_job, job_hash, pack_job};
