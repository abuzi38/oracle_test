//! Public readers expose current working heads only; closed jobs have no archive.
use super::*;

pub(super) fn lookup(db: &Connection, id: &str) -> Result<Option<Value>> {
    let row: Option<(String,String,String,Option<String>)> = db.query_row(
        "SELECT job_id,record,status,anchor FROM fifty_heads WHERE job_id=?1 OR json_extract(record,'$.genesis_txid')=?1",
        [id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
    ).optional()?;
    row.map(|(id,raw,status,anchor)| Ok(json!({"job_id":id,"record":serde_json::from_str::<Value>(&raw)?,"status":status,"anchor":anchor}))).transpose()
}

pub(super) fn usage(db: &Connection) -> Result<Value> {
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
    let (archived, bytes) = (0i64, 0i64);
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
    /// Match current working heads by the exact spent outpoint.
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
            }
        }
        Ok(heads.into_values().collect())
    }
}
