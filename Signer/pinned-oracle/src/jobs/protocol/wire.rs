use super::*;
pub fn job_hash(j: &Value) -> Result<String> {
    validate(j)?;
    let mut h = Sha256::new();
    h.update(b"ORAKEL-JOB\0v2\0");
    h.update(canonical(j)?);
    Ok(hex::encode(h.finalize()))
}
pub fn decode_job(p: &[u8]) -> Result<Value> {
    ensure!(p.len() >= 7 && &p[..5] == b"OJOB\x02", "OJOB envelope");
    let n = u16::from_be_bytes([p[5], p[6]]) as usize;
    ensure!(p.len() == n + 7, "envelope length");
    let j = loads(&p[7..])?;
    validate(&j)?;
    ensure!(
        canonical(&j)? == p[7..] && j["v"] == p[4],
        "noncanonical/version mismatch"
    );
    Ok(j)
}
pub fn pack_job(j: &Value) -> Result<Vec<u8>> {
    validate(j)?;
    let raw = canonical(j)?;
    let mut out = b"OJOB".to_vec();
    out.push(j["v"].as_u64().unwrap() as u8);
    out.extend((raw.len() as u16).to_be_bytes());
    out.extend(raw);
    Ok(out)
}
