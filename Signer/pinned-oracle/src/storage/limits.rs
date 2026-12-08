use super::*;

// Aggregate disk/count budgets are operator choices. A bounded record and bounded
// scan batches still constrain individual untrusted inputs and in-memory work.
pub(super) fn parse(value: Option<Value>) -> Result<BTreeMap<String, i64>> {
    let mut limits: BTreeMap<String, i64> = [
        ("max_jobs", i64::MAX),
        ("max_fifty_archive_bytes", i64::MAX),
        ("max_reports", i64::MAX),
        ("max_wallet_cells", i64::MAX),
        ("max_report_bytes", 2 * 1024 * 1024),
        ("max_outbox_bytes", i64::MAX),
        ("max_discovery_evidence_bytes", i64::MAX),
        ("max_wallet_bytes", i64::MAX),
        ("max_db_bytes", i64::MAX),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value))
    .collect();
    if let Some(value) = value {
        for (key, value) in value.as_object().context("limits must be an object")? {
            ensure!(limits.contains_key(key), "unknown state limit {key}");
            let n = integer(value)?;
            ensure!(
                n >= 0 && (key != "max_report_bytes" || n > 0),
                "invalid state limit"
            );
            limits.insert(key.clone(), if n == 0 { i64::MAX } else { n });
        }
    }
    ensure!(
        limits["max_db_bytes"] >= 65536,
        "database limit must be at least 65536 bytes"
    );
    Ok(limits)
}

pub(super) fn public(limit: i64) -> i64 {
    if limit == i64::MAX { 0 } else { limit }
}
