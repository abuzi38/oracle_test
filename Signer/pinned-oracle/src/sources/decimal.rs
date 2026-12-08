//! Exact 41-byte numeric values used by supported oracle profiles.
use crate::transactions::encoding::{decode_i64 as read, encode_i64 as integer};
use anyhow::{Context, Result, ensure};
pub fn validate_decimal(v: &[u8; 41]) -> Result<()> {
    ensure!(v[0] <= 2, "decimal sign");
    if v[0] == 0 {
        ensure!(v.iter().all(|x| *x == 0), "canonical zero");
        return Ok(());
    }
    ensure!(
        (-1_000_000..=1_000_000).contains(&read(&v[1..9])?),
        "adjusted exponent range"
    );
    for i in 0..4 {
        let n = read(&v[9 + i * 8..17 + i * 8])?;
        ensure!((0..10_000_000_000_000_000).contains(&n), "decimal limb");
        if i == 0 {
            ensure!(n >= 1_000_000_000_000_000, "decimal normalization");
        }
    }
    Ok(())
}
/// Parse the original JSON numeric lexeme with no floating point conversion.
pub fn parse_decimal(lexeme: &str) -> Result<[u8; 41]> {
    ensure!(
        lexeme.is_ascii() && !lexeme.is_empty() && lexeme.len() <= 16384,
        "number bounds"
    );
    // The grammar is immutable; only captures belong to the current source value.
    static GRAMMAR: std::sync::OnceLock<std::result::Result<regex::Regex, String>> =
        std::sync::OnceLock::new();
    let grammar = GRAMMAR
        .get_or_init(|| {
            regex::Regex::new(r"\A(-?)(0|[1-9][0-9]*)(?:\.([0-9]+))?(?:[eE]([+-]?[0-9]+))?\z")
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    let caps = grammar.captures(lexeme).context("JSON numeric lexeme")?;
    let fraction = caps.get(3).map(|m| m.as_str()).unwrap_or("");
    let all = format!("{}{}", &caps[2], fraction);
    let digits = all.trim_start_matches('0');
    if digits.is_empty() {
        return Ok([0; 41]);
    }
    let significant = digits.trim_end_matches('0');
    ensure!(significant.len() <= 64, "more than 64 significant digits");
    let explicit = caps.get(4).map(|m| m.as_str()).unwrap_or("0");
    let exp_digits = explicit
        .trim_start_matches(['+', '-'])
        .trim_start_matches('0');
    ensure!(exp_digits.len() <= 7, "exponent range");
    let e = if exp_digits.is_empty() {
        0
    } else {
        exp_digits.parse::<i64>()?
    } * if explicit.starts_with('-') { -1 } else { 1 };
    let adjusted = e - fraction.len() as i64 + digits.len() as i64 - 1;
    ensure!(
        (-1_000_000..=1_000_000).contains(&adjusted),
        "adjusted exponent range"
    );
    let mut v = [0; 41];
    v[0] = if &caps[1] == "-" { 2 } else { 1 };
    v[1..9].copy_from_slice(&integer(adjusted)?);
    let padded = format!("{significant:0<64}");
    for i in 0..4 {
        v[9 + i * 8..17 + i * 8].copy_from_slice(&integer(padded[16 * i..16 * (i + 1)].parse()?)?);
    }
    validate_decimal(&v)?;
    Ok(v)
}
