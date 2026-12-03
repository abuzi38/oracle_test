//! Final public results leave the working set only after their reorg/evidence pin expires.
use super::*;
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use std::io::{Read, Write};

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
            }
        }
        Ok(heads.into_values().collect())
    }

    pub(super) fn archive_closed_fifty(&self) -> Result<()> {
        // Both directions of the retained events matter. A recently inspected old
        // result must still rewind to its previous finalized head.
        let candidates = self.rows(
            concat!(
"SELECT h.* FROM fifty_heads h WHERE h.status='closed' AND h.anchor IS NOT NULL
             AND NOT ",
"EXISTS(SELECT 1 FROM scan_history s WHERE s.anchor=h.anchor)
             AND NOT EXISTS(SELECT 1 FROM ",
"fifty_events e JOIN scan_history s ON s.anchor=e.anchor WHERE e.job_id=h.job_id)
             AND NOT ",
"EXISTS(SELECT 1 FROM wallet_transactions w WHERE w.status IN ('prepared','submitted') AND
               ",
"(EXISTS(SELECT 1 FROM fifty_receipts r WHERE r.txid=w.txid AND r.job_id=h.job_id) OR
                ",
"EXISTS(SELECT 1 FROM fifty_admissions a WHERE a.txid=w.txid AND a.job_id=h.job_id)))
             ORDER BY ",
"h.job_id"
),
            [],
        )?;
        if candidates.is_empty() {
            return Ok(());
        }
        let reserved = self.reserved_inputs()?;
        let mut used: i64 = if self.limits["max_fifty_archive_bytes"] == i64::MAX {
            0
        } else {
            self.db.query_row(
                "SELECT coalesce(sum(length(record)),0) FROM fifty_closed_archive",
                [],
                |r| r.get(0),
            )?
        };
        for head in candidates {
            let id = field(&head, "job_id")?;
            let mut record: Value = serde_json::from_str(field(&head, "record")?)?;
            let (txid, index) = point(&record["job"]["outpoint"])?;
            if reserved.contains(&(txid.clone(), index)) {
                continue;
            }
            // Frozen API choices move with the durable result, freeing the hot
            // observation budget without losing evidence or drawing a new source.
            let observations = self.rows(
                "SELECT node_key,observation FROM fifty_observations WHERE job_id=?",
                [id],
            )?;
            for row in observations {
                let node = field(&row, "node_key")?;
                record["local_observations"][node] =
                    serde_json::from_str(field(&row, "observation")?)?;
            }
            let raw = canonical(&record)?;
            ensure!(
                raw.len() as u64 <= MAX_DECODED_RECORD,
                "Fifty archive record exceeds safe decoded capacity; cursor retained"
            );
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(raw.as_bytes())?;
            let bytes = encoder.finish()?;
            let old: i64 = self.db.query_row("SELECT coalesce((SELECT length(record) FROM fifty_closed_archive WHERE job_id=?),0)", [id], |r| r.get(0))?;
            used = used
                .checked_sub(old)
                .and_then(|v| v.checked_add(bytes.len() as i64))
                .context("Fifty archive byte accounting overflow")?;
            ensure!(
                used <= self.limits["max_fifty_archive_bytes"],
                "Fifty result archive byte capacity reached; cursor retained; increase storage.max_fifty_archive_bytes and max_db_bytes or export verified results before an explicit retention change"
            );
            self.db.execute(concat!(
"INSERT INTO fifty_closed_archive(job_id,genesis_txid,head_txid,head_index,anchor,record,decoded_bytes) ",
"VALUES(?,?,?,?,?,?,?) ON CONFLICT(job_id) DO UPDATE SET ",
"genesis_txid=excluded.genesis_txid,head_txid=excluded.head_txid,head_index=excluded.head_index,anchor=excluded.anchor,record=excluded.record,decoded_bytes=excluded.decoded_bytes"
),
                params![id,record["genesis_txid"].as_str(),txid,index,field(&head,"anchor")?,bytes,raw.len() as i64])?;
            self.db
                .execute("DELETE FROM fifty_events WHERE job_id=?", [id])?;
            self.db
                .execute("DELETE FROM fifty_heads WHERE job_id=?", [id])?;
            self.db
                .execute("DELETE FROM fifty_observations WHERE job_id=?", [id])?;
            // Signed variants, receipts, outbox rows and input reservations remain
            // separate immutable financial evidence. Frozen observations are above.
        }
        if self.limits["max_fifty_archive_bytes"] != i64::MAX
            && used > 0
            && used
                >= self.limits["max_fifty_archive_bytes"]
                    - self.limits["max_fifty_archive_bytes"] / 10
        {
            crate::logging::event(
                "fifty_result_archive_near_capacity increase_storage_budget_or_export_results",
            );
        }
        Ok(())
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
    fn accepted_inspect_rehydrates_indexed_archive_and_rewinds_to_finalized_baseline() -> Result<()>
    {
        let s = Store::open(Path::new(":memory:"), None)?;
        scan(&s, 1, Some(record(101)))?;
        for anchor in 2..=257 {
            scan(&s, anchor, None)?;
        }
        assert!(s.fifty_jobs()?.is_empty());
        let event = |tx| json!({"transaction":{"inputs":[{"previousOutpoint":{"transactionId":h(tx),"index":2}}]}});
        let heads = s.fifty_heads_for_events(&[event(101)])?;
        assert_eq!(heads.len(), 1);
        assert_eq!(heads[0]["record"], record(101));
        assert!(s.fifty_heads_for_events(&[event(999)])?.is_empty());
        scan(&s, 258, Some(record(102)))?;
        let snapshot = s.recovery_snapshot()?;
        s.recover_reorg_verified(&h(258), &[h(258)], &h(257), &snapshot, &[], &[])?;
        assert_eq!(s.fifty_job(&h(1))?.unwrap()["record"], record(101));
        scan(&s, 258, Some(record(102)))?;
        for anchor in 259..=514 {
            scan(&s, anchor, None)?;
        }
        assert!(s.fifty_jobs()?.is_empty());
        assert!(s.fifty_heads_for_events(&[event(101)])?.is_empty());
        assert_eq!(s.fifty_heads_for_events(&[event(102)])?.len(), 1);
        assert_eq!(s.fifty_head(&h(1000))?.unwrap()["record"], record(102));
        Ok(())
    }
}
