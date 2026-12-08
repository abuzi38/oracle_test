//! Validated source extraction with exact JSON tokens and timestamp evidence.
use crate::jobs::protocol::{
    MAX_SAFE, decimal, integer, loads, pointer, raw_pointer, text, validate, validate_collection,
};
use anyhow::{Context, Result, ensure};
use num_bigint::BigInt;
use num_rational::BigRational;
use num_traits::One;
use serde_json::{Value, json};
fn numeric(s: &str) -> Result<BigRational> {
    let (base, exp) = if let Some(i) = s.find(['e', 'E']) {
        (&s[..i], s[i + 1..].parse::<i32>()?)
    } else {
        (s, 0)
    };
    ensure!(
        s.len() <= 128 && exp.unsigned_abs() <= 128,
        "number magnitude limit"
    );
    let v = decimal(base)?;
    Ok(if exp >= 0 {
        v * BigInt::from(10).pow(exp as u32)
    } else {
        v / BigInt::from(10).pow((-exp) as u32)
    })
}
pub fn timestamp(v: &Value, f: &str) -> Result<Option<BigRational>> {
    if f == "s" || f == "ms" {
        return Ok(Some(BigRational::new(
            BigInt::from(integer(v, 0, u64::MAX)?),
            BigInt::from(if f == "ms" { 1000 } else { 1 }),
        )));
    }
    let s = text(v, 64, false)?;
    if f == "date" {
        ensure!(
            s.len() == 10
                && s.as_bytes()[4] == b'-'
                && s.as_bytes()[7] == b'-'
                && s.bytes()
                    .enumerate()
                    .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit()),
            "date format"
        );
        chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")?;
        return Ok(None);
    }
    ensure!(
        f == "rfc3339" && s.contains('T') && !s.ends_with("-00:00"),
        "RFC3339 subset required"
    );
    let re = regex::Regex::new(
        r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d{1,9})?(?:Z|[+-]\d{2}:\d{2})$",
    )?;
    ensure!(re.is_match(s), "RFC3339 subset required");
    let dt = chrono::DateTime::parse_from_rfc3339(s)?;
    ensure!(
        dt.timestamp_subsec_nanos() < 1000000000,
        "leap seconds forbidden"
    );
    Ok(Some(
        BigRational::from_integer(BigInt::from(dt.timestamp()))
            + BigRational::new(
                BigInt::from(dt.timestamp_subsec_nanos()),
                BigInt::from(1000000000),
            ),
    ))
}
pub fn rational_string(r: &BigRational) -> String {
    if r.denom() == &BigInt::one() {
        r.numer().to_string()
    } else {
        format!("{}/{}", r.numer(), r.denom())
    }
}
pub fn extract(j: &Value, request: &Value) -> Result<Value> {
    use base64::Engine;
    extract_bytes(
        j,
        integer(&request["source_index"], 0, 2)? as usize,
        &base64::engine::general_purpose::STANDARD.decode(text(
            &request["response_base64"],
            6 * 1024 * 1024,
            true,
        )?)?,
        integer(&request["target"], 0, MAX_SAFE)?,
    )
}
pub fn extract_bytes(j: &Value, index: usize, response: &[u8], target: u64) -> Result<Value> {
    extract_validated_bytes(j, index, response, target, false)
}
pub(crate) fn extract_collection_bytes(
    j: &Value,
    index: usize,
    response: &[u8],
    target: u64,
) -> Result<Value> {
    extract_validated_bytes(j, index, response, target, true)
}
fn extract_validated_bytes(
    j: &Value,
    index: usize,
    response: &[u8],
    target: u64,
    collection: bool,
) -> Result<Value> {
    if collection || j["profile"] == "oracle-http-collection/1" {
        validate_collection(j)?;
    } else {
        validate(j)?;
    }
    let sources = j["sources"].as_array().unwrap();
    let s = sources.get(index).context("source index")?;
    let t = &j["time"];
    let start = t["start"].as_u64().unwrap();
    let step = t["step"].as_u64().unwrap();
    ensure!(target == start, "target not scheduled");
    ensure!(
        response.len() <= s["limit"].as_u64().unwrap_or(1048576) as usize,
        "response size limit"
    );
    let doc = loads(response)?;
    if let Some(c) = s["checks"].as_array() {
        for c in c {
            ensure!(
                json_equal(pointer(&doc, c["path"].as_str().unwrap())?, &c["eq"]),
                "source check failed"
            )
        }
    }
    let sel = &s["select"];
    let mut observed = None;
    // Resolve the pointer before timestamp checks so missing fields never become answers.
    pointer(&doc, sel["path"].as_str().unwrap())?;
    let mut stamp = Value::Null;
    if !s["stamp"].is_null() {
        let st = &s["stamp"];
        stamp = pointer(&doc, st["path"].as_str().unwrap())?.clone();
        let dt = timestamp(&stamp, st["format"].as_str().unwrap())?;
        if st["format"] == "date" {
            let day = chrono::NaiveDate::parse_from_str(
                stamp.as_str().context("date string")?,
                "%Y-%m-%d",
            )?;
            let target_day = chrono::DateTime::from_timestamp(target as i64, 0)
                .context("target date")?
                .date_naive();
            let days = (target_day - day).num_days();
            ensure!(
                days >= 0 && days <= st["max_days"].as_i64().unwrap_or(7),
                "STALE_DATE or FUTURE_DATE"
            )
        }
        observed = dt;
    }
    if let Some(o) = &observed {
        let low = BigRational::from_integer(
            BigInt::from(target) - BigInt::from(t["age"].as_u64().unwrap_or(step)),
        );
        let high = BigRational::from_integer(BigInt::from(
            target
                + t["window"].as_u64().unwrap_or(step.min(60))
                + t["future"].as_u64().unwrap_or(0),
        ));
        ensure!(o >= &low && o <= &high, "STALE or FUTURE_TIMESTAMP")
    };
    let value = raw_pointer(response, sel["path"].as_str().unwrap())?;
    Ok(
        json!({"value":value,"source_time":observed.as_ref().map(rational_string),"source_stamp":stamp,"source_age_known":observed.is_some()}),
    )
}
pub fn json_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => {
            match (numeric(&a.to_string()), numeric(&b.to_string())) {
                (Ok(a), Ok(b)) => a == b,
                _ => false,
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| json_equal(a, b))
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, a)| b.get(k).map(|b| json_equal(a, b)).unwrap_or(false))
        }
        _ => a == b,
    }
}
