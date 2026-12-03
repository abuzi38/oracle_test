//! Final public results leave the working set only after their reorg/evidence pin expires.
use super::*;
use flate2::read::GzDecoder;
use std::io::Read;

// Public readers do not load configuration. Bound decompression even for a corrupt DB.
const MAX_DECODED_RECORD: u64 = 64 * 1024 * 1024;

pub(super) fn lookup(db: &Connection, id: &str) -> Result<Option<Value>> {
    let row: Option<(String, String, String, Option<String>)> = db.query_row(
        "SELECT job_id,record,status,anchor FROM fifty_heads WHERE job_id=?1 OR json_extract(record,'$.genesis_txid')=?1",
        [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    ).optional()?;
    if let Some((id, raw, status, anchor)) = row {
        return Ok(Some(
            json!({"job_id":id,"record":serde_json::from_str::<Value>(&raw)?,"status":status,"anchor":anchor}),
        ));
    }
    let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='fifty_closed_archive')", [], |r| r.get(0))?;
    if !exists {
        return Ok(None);
    }
    let row: Option<(String, String, Vec<u8>, i64)> = db.query_row(
        "SELECT job_id,anchor,record,decoded_bytes FROM fifty_closed_archive WHERE job_id=?1 OR genesis_txid=?1",
        [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    ).optional()?;
    row.map(|(id, anchor, bytes, decoded)| {
        ensure!((0..=MAX_DECODED_RECORD as i64).contains(&decoded), "Fifty archive decoded size invalid");
        let mut raw = Vec::new();
        GzDecoder::new(bytes.as_slice()).take(decoded as u64 + 1).read_to_end(&mut raw)?;
        ensure!(raw.len() as i64 == decoded, "Fifty archive decoded size differs");
        Ok(json!({"job_id":id,"record":serde_json::from_slice::<Value>(&raw)?,"status":"closed","anchor":anchor}))
    }).transpose()
}

pub(super) fn usage(db: &Connection) -> Result<Value> {
    let exists: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='fifty_closed_archive')",[],|r|r.get(0))?;
    if !exists {
        return Ok(json!({}));
    }
    let active: i64 = db.query_row(
        "SELECT count(*) FROM fifty_heads WHERE status!='closed'",
        [],
        |r| r.get(0),
    )?;
    let hot_closed: i64 = db.query_row(
        "SELECT count(*) FROM fifty_heads WHERE status='closed'",
        [],
        |r| r.get(0),
    )?;
    let (archived, bytes): (i64, i64) = db.query_row(
        "SELECT count(*),coalesce(sum(length(record)),0) FROM fifty_closed_archive",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let limits: Option<String> = db
        .query_row(
            "SELECT value FROM metadata WHERE key='fifty_storage_limits'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let database_bytes: i64 = db.query_row(
        "SELECT page_count*page_size FROM pragma_page_count(),pragma_page_size()",
        [],
        |r| r.get(0),
    )?;
    let limits: Value = limits
        .map(|v| serde_json::from_str(&v))
        .transpose()?
        .unwrap_or(json!({"max_jobs":0,"max_fifty_archive_bytes":0,"max_db_bytes":0}));
    let mut warnings = Vec::new();
    for (resource, used, limit) in [
        ("active_jobs", active, integer(&limits["max_jobs"])?),
        (
            "database_bytes",
            database_bytes,
            integer(&limits["max_db_bytes"])?,
        ),
        (
            "closed_result_archive",
            bytes,
            integer(&limits["max_fifty_archive_bytes"])?,
        ),
    ] {
        if limit > 0 && used > 0 && used >= limit - limit / 10 {
            warnings.push(json!({
"resource":resource,
"used":used,
"limit":limit,
"action":"increase the configured storage budget; never delete financial evidence to bypass capacity"
}));
        }
    }
    Ok(json!({
    "active_jobs":active,
    "hot_closed_jobs":hot_closed,
    "archived_results":archived,
    "archive_compressed_bytes":bytes,
    "database_bytes":database_bytes,
    "limits":limits,
    "warnings":warnings
    }))
}

impl Store {
    /// Archive lookup is indexed by the exact spent head, never by loading every old result.
    pub(crate) fn fifty_heads_for_events(&self, events: &[Value]) -> Result<Vec<Value>> {
        let mut heads = BTreeMap::new();
        let mut inputs = BTreeSet::new();
        for event in events {
            for input in event["transaction"]["inputs"]
                .as_array()
                .into_iter()
                .flatten()
            {
                let (txid, index) = point(&input["previousOutpoint"])?;
                if !inputs.insert((txid.clone(), index)) {
                    continue;
                }
                for row in self.rows(
                    "SELECT job_id,record,status,anchor FROM fifty_heads \
                     WHERE json_extract(record,'$.job.outpoint.transactionId')=? \
                     AND json_extract(record,'$.job.outpoint.index')=?",
                    params![txid, index],
                )? {
                    let id = field(&row, "job_id")?.to_owned();
                    let mut row = row;
                    row["record"] = serde_json::from_str(field(&row, "record")?)?;
                    heads.insert(id, row);
                }
                let id: Option<String> = self.db.query_row(
                    "SELECT job_id FROM fifty_closed_archive WHERE head_txid=? AND head_index=?",
                    params![txid,index], |r|r.get(0),
                ).optional()?;
                if let Some(id) = id
                    && !heads.contains_key(&id)
                {
                    heads.insert(
                        id.clone(),
                        lookup(&self.db, &id)?.context("Fifty archived head missing")?,
                    );
                }
                let id: Option<String> = self
                    .db
                    .query_row(
                        "SELECT job_id FROM fifty_refund_proofs WHERE head_txid=? AND head_index=?",
                        params![txid, index],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(id) = id
                    && !heads.contains_key(&id)
                    && let Some(proof) = self.fifty_refund_proof(&id)?
                {
                    heads.insert(
                        id.clone(),
                        json!({"job_id":id,"status":"closed",
                        "anchor":proof["anchor"],"record":proof}),
                    );
                }
            }
        }
        Ok(heads.into_values().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn h(n: u64) -> String {
        format!("{n:064x}")
    }
    fn record(tx: u64) -> Value {
        json!({"genesis_txid":h(1000),"job":{"outpoint":{"transactionId":h(tx),"index":2}},"median":"42"})
    }
    fn scan(s: &Store, anchor: u64, next: Option<Value>) -> Result<()> {
        let updates = next
            .map(|record| {
                json!({
                "job_id":h(1),
                "txid":h(anchor+10000),
                "anchor":h(anchor),
                "status":"closed",
                "record":record
                })
            })
            .into_iter()
            .collect::<Vec<_>>();
        s.apply_scan(&json!({"cursor":h(anchor),"scan_anchors":[h(anchor)],"accepted_txids":[h(anchor+10000)],"fifty_updates":updates}))
    }
    #[test]
    fn terminal_retirement_forgets_public_results_and_cannot_rehydrate_them() -> Result<()> {
        let s = Store::open(Path::new(":memory:"), None)?;
        scan(&s, 1, Some(record(101)))?;
        for anchor in 2..=257 {
            scan(&s, anchor, None)?;
        }
        assert!(s.fifty_jobs()?.is_empty());
        assert!(s.fifty_job(&h(1))?.is_none());
        assert!(s.fifty_job_retired(&h(1))?);
        assert!(s.fifty_job_retired(&h(1000))?);
        let event = json!({"transaction":{"inputs":[{"previousOutpoint":{"transactionId":h(101),"index":2}}]}});
        assert!(s.fifty_heads_for_events(&[event])?.is_empty());
        scan(&s, 258, Some(record(102)))?;
        assert!(s.fifty_job(&h(1))?.is_none());
        let snapshot = s.recovery_snapshot()?;
        s.recover_reorg_verified(&h(258), &[h(258)], &h(257), &snapshot, &[], &[])?;
        assert!(s.fifty_job_retired(&h(1))?);
        assert!(s.fifty_job(&h(1))?.is_none());
        Ok(())
    }
}
