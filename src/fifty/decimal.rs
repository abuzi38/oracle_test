use super::*;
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
fn compare(a: &[u8; 41], b: &[u8; 41]) -> std::cmp::Ordering {
    let sign = |v: &[u8; 41]| if v[0] == 2 { -1 } else { v[0] as i64 };
    let sa = sign(a);
    let sb = sign(b);
    if sa != sb {
        return sa.cmp(&sb);
    }
    if sa == 0 {
        return std::cmp::Ordering::Equal;
    }
    let mut order = read(&a[1..9]).unwrap().cmp(&read(&b[1..9]).unwrap());
    for i in 0..4 {
        order = order.then(
            read(&a[9 + i * 8..17 + i * 8])
                .unwrap()
                .cmp(&read(&b[9 + i * 8..17 + i * 8]).unwrap()),
        );
    }
    if sa < 0 { order.reverse() } else { order }
}
pub(super) fn median(records: &[Vec<u8>]) -> Result<[u8; 41]> {
    ensure!(
        !records.is_empty() && records.len() <= 50,
        "median record count"
    );
    let mut rows = Vec::new();
    for r in records {
        ensure!(r.len() == 121, "record width");
        let v: [u8; 41] = r[80..121].try_into()?;
        validate_decimal(&v)?;
        let w = read(&r[64..72])? / STAKE_ATOMS;
        ensure!(w > 0, "positive median weight");
        rows.push((v, w));
    }
    rows.sort_by(|a, b| compare(&a.0, &b.0));
    let total = rows
        .iter()
        .try_fold(0i64, |sum, r| sum.checked_add(r.1))
        .context("weight overflow")?;
    let rank = total / 2 + total % 2;
    let mut sum = 0;
    for (v, w) in rows {
        sum += w;
        if sum >= rank {
            return Ok(v);
        }
    }
    bail!("median missing")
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
