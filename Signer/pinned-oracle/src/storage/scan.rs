use super::*;
impl Store {
    pub(super) fn reorg_epoch(&self) -> Result<i64> {
        let raw = self.meta("reorg_epoch")?.context("missing reorg epoch")?;
        let n = raw.parse::<i64>()?;
        ensure!(
            n >= 0 && n.to_string() == raw,
            "invalid reorg epoch; recovery disabled"
        );
        Ok(n)
    }
    pub(super) fn confirmation_anchors(&self) -> Result<BTreeMap<String, String>> {
        let a: BTreeMap<String, String> = serde_json::from_str(
            &self
                .meta("outbox_confirmation_anchors")?
                .unwrap_or_else(|| "{}".into()),
        )?;
        ensure!(
            a.len() as i64 <= self.limits["max_reports"],
            "confirmation anchor limit"
        );
        for (t, a) in &a {
            text(t, "confirmation txid")?;
            text(a, "confirmation anchor")?;
        }
        Ok(a)
    }
    pub(super) fn set_confirmation_anchors(&self, a: &BTreeMap<String, String>) -> Result<()> {
        ensure!(
            a.len() as i64 <= self.limits["max_reports"],
            "confirmation anchor limit"
        );
        let raw = serde_json::to_string(a)?;
        let used: i64 = if self.limits["max_outbox_bytes"] == i64::MAX {
            0
        } else {
            self.db.query_row(concat!(
"SELECT (SELECT coalesce(sum(length(CAST(payload AS BLOB))),0) FROM reports)+(SELECT ",
"coalesce(sum(length(CAST(payload AS BLOB))),0) FROM wallet_transactions)"
),[],|r|r.get(0))?
        };
        ensure!(
            a.is_empty() || used + raw.len() as i64 <= self.limits["max_outbox_bytes"],
            "confirmation anchors exceed outbox bytes"
        );
        if a.is_empty() {
            self.db.execute(
                "DELETE FROM metadata WHERE key='outbox_confirmation_anchors'",
                [],
            )?;
        } else if self.meta("outbox_confirmation_anchors")?.as_deref() != Some(&raw) {
            self.set_meta("outbox_confirmation_anchors", &raw)?;
        }
        Ok(())
    }
    pub(super) fn retained_txids(&self) -> Result<BTreeSet<String>> {
        let mut ids = BTreeSet::new();
        for row in self.rows("SELECT txid FROM wallet_transactions UNION SELECT txid FROM reports WHERE txid IS NOT NULL", [])? {
            ids.insert(field(&row, "txid")?.to_owned());
        }
        Ok(ids)
    }
    pub fn wallet_candidates(&self) -> Result<Vec<Value>> {
        let rows=self.rows(concat!(
"SELECT a.txid,a.output_index,a.cell FROM wallet_recovery_cells a WHERE NOT EXISTS(SELECT 1 FROM wallet_cells c",
" WHERE c.txid=a.txid AND c.output_index=a.output_index) UNION ALL SELECT txid,output_index,cell FROM ",
"wallet_cells ORDER BY txid,output_index"
),[])?;
        rows.iter()
            .map(|r| Ok(serde_json::from_str(field(r, "cell")?)?))
            .collect()
    }
    pub(super) fn wallet_identity(cell: &Value) -> Value {
        // The SDK's optional covenant ID uses null where legacy hints omit it.
        // Normalize only this comparison view; all other identity fields retain
        // exact presence and value, and stored proof extensions stay unchanged.
        json!(
            [
                "/asset",
                "/amount_raw",
                "/utxoEntry/amount",
                "/utxoEntry/scriptPublicKey",
                "/utxoEntry/covenantId",
                "/utxoEntry/isCoinbase"
            ]
            .map(|path| {
                let value = cell.pointer(path);
                if path == "/utxoEntry/covenantId" && value.is_none_or(Value::is_null) {
                    json!([false, Value::Null])
                } else {
                    json!([value.is_some(), value])
                }
            })
        )
    }

    pub(super) fn archive_spent(&self, spent: &[Value], anchor: &str) -> Result<()> {
        if spent.is_empty() {
            return Ok(());
        }
        let (_, mut recovery_count, _) = self.wallet_usage()?;
        for p in spent {
            let (t, i) = point(p)?;
            let raw: Option<String> = self
                .db
                .query_row(
                    "SELECT cell FROM wallet_cells WHERE txid=? AND output_index=?",
                    params![t, i],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(raw) = raw {
                recovery_count -= self.db.execute(
                    "DELETE FROM wallet_recovery_cells WHERE txid=? AND output_index=?",
                    params![t, i],
                )? as i64;
                self.db.execute(
                    "DELETE FROM wallet_cells WHERE txid=? AND output_index=?",
                    params![t, i],
                )?;
                // Moving an existing cell does not increase shared wallet bytes.
                ensure!(
                    recovery_count < self.limits["max_wallet_cells"],
                    "wallet recovery count limit reached"
                );
                recovery_count += 1;
                self.db.execute(
                    "INSERT INTO wallet_recovery_cells VALUES(?,?,?,?)",
                    params![t, i, raw, anchor],
                )?;
            }
        }
        Ok(())
    }
    fn archive_hints(&self, hints: &[Value], anchor: &str, upserts: &[Value]) -> Result<()> {
        if hints.is_empty() {
            return Ok(());
        }
        let live = upserts.iter().map(point).collect::<Result<BTreeSet<_>>>()?;
        let (_, mut recovery_count, mut used_bytes) = self.wallet_usage()?;
        for cell in hints {
            let (t, i) = point(cell)?;
            let raw = canonical(cell)?;
            ensure!(raw.len() <= 32768, "wallet hint too large");
            let mut found = false;
            for table in ["wallet_cells", "wallet_recovery_cells"] {
                let old: Option<String> = self
                    .db
                    .query_row(
                        &format!("SELECT cell FROM {table} WHERE txid=? AND output_index=?"),
                        params![t, i],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(old) = old {
                    let old: Value = serde_json::from_str(&old)?;
                    ensure!(
                        Self::wallet_identity(&old) == Self::wallet_identity(cell),
                        "wallet hint identity changed"
                    );
                    found = true;
                    break;
                }
            }
            if !found && !live.contains(&(t.clone(), i)) {
                ensure!(
                    recovery_count < self.limits["max_wallet_cells"],
                    "wallet recovery count limit reached"
                );
                used_bytes = used_bytes
                    .checked_add(raw.len() as i64)
                    .context("wallet hint byte overflow")?;
                ensure!(
                    used_bytes <= self.limits["max_wallet_bytes"],
                    "wallet byte limit reached"
                );
                recovery_count += 1;
                self.db.execute(
                    "INSERT INTO wallet_recovery_cells VALUES(?,?,?,?)",
                    params![t, i, raw, anchor],
                )?;
            }
        }
        Ok(())
    }
    fn record_scan(
        &self,
        previous: Option<&str>,
        cursor: &str,
        anchors: Option<&[String]>,
        affected: bool,
    ) -> Result<()> {
        let Some(anchors) = anchors else {
            return Ok(());
        };
        let head: Option<String> = self
            .db
            .query_row(
                "SELECT anchor FROM scan_history ORDER BY rowid DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        ensure!(
            head.is_none() || head.as_deref() == previous,
            "scan history does not match cursor"
        );
        // No retained anchor can age out without chain progress. Preserve the
        // continuity check above and the caller's financial maintenance below.
        if anchors.is_empty() && previous.is_some() && head.as_deref() == previous && !affected {
            return Ok(());
        }
        let epoch = self.reorg_epoch()?;
        let anchors = if previous.is_none() && anchors.is_empty() {
            vec![cursor.to_string()]
        } else {
            anchors.to_vec()
        };
        let mut p = previous.map(str::to_owned);
        for a in anchors {
            self.db.execute(
                "INSERT INTO scan_history(anchor,previous_anchor,epoch,affected) VALUES(?,?,?,?)",
                params![a, p, epoch, affected as i64],
            )?;
            p = Some(a);
        }
        self.db.execute("DELETE FROM wallet_recovery_cells WHERE anchor IN(SELECT anchor FROM scan_history ORDER BY rowid DESC LIMIT -1 OFFSET ?)",[MAX_SCAN_HISTORY_ANCHORS as i64])?;
        self.db.execute("DELETE FROM scan_history WHERE rowid IN(SELECT rowid FROM scan_history ORDER BY rowid DESC LIMIT -1 OFFSET ?)",[MAX_SCAN_HISTORY_ANCHORS as i64])?;
        loop {
            let bytes:i64=self.db.query_row(concat!(
"SELECT coalesce(sum(length(CAST(anchor AS BLOB))+coalesce(length(CAST(previous_anchor AS ",
"BLOB)),0)+length(CAST(epoch AS TEXT))+17),0) FROM scan_history"
),[],|r|r.get(0))?;
            if bytes <= MAX_SCAN_HISTORY_BYTES {
                break;
            }
            self.db.execute("DELETE FROM wallet_recovery_cells WHERE anchor IN(SELECT anchor FROM scan_history ORDER BY rowid LIMIT 1)",[])?;
            self.db.execute(
                "DELETE FROM scan_history WHERE rowid=(SELECT min(rowid) FROM scan_history)",
                [],
            )?;
        }
        Ok(())
    }
    pub fn apply_scan(&self, batch: &Value) -> Result<()> {
        let cursor = text(field(batch, "cursor")?, "cursor")?;
        let arr = |key: &str| -> Result<Vec<Value>> {
            match batch.get(key) {
                None => Ok(vec![]),
                Some(v) => Ok(v.as_array().context("batch field must be array")?.clone()),
            }
        };
        let jobs = arr("jobs")?;
        let fifty_updates = arr("fifty_updates")?;
        let fifty_events = arr("fifty_events")?;
        let reward_updates = arr("reward_updates")?;
        let reward_spends = arr("reward_spends")?;
        let upserts = arr("wallet_upserts")?;
        let spent = arr("wallet_spent")?;
        let hints = arr("wallet_hints")?;
        let accepted = arr("accepted_txids")?
            .iter()
            .map(|v| {
                let t = v.as_str().context("accepted txid string")?;
                Ok(text(t, "accepted txid")?.to_owned())
            })
            .collect::<Result<BTreeSet<_>>>()?;
        ensure!(accepted.len() <= 100000, "accepted batch too large");
        let anchors = match batch.get("scan_anchors").filter(|v| !v.is_null()) {
            None => None,
            Some(v) => Some(
                v.as_array()
                    .context("anchors array")?
                    .iter()
                    .map(|v| Ok(text(v.as_str().context("anchor string")?, "anchor")?.to_owned()))
                    .collect::<Result<Vec<_>>>()?,
            ),
        };
        if let Some(a) = &anchors {
            ensure!(
                a.len() <= MAX_SCAN_HISTORY_ANCHORS
                    && a.iter().collect::<BTreeSet<_>>().len() == a.len()
                    && (a.is_empty() || a.last().map(String::as_str) == Some(cursor)),
                "invalid scan anchors"
            );
        }
        let local = match batch.get("local_effect") {
            None => false,
            Some(v) => v.as_bool().context("local effect boolean")?,
        };
        self.write(|| {
            let previous = self.get_cursor()?;
            let before = self.reorg_epoch()?;
            let previous_epoch: Option<i64> = self.db.query_row(
                "SELECT epoch FROM scan_history WHERE anchor=?", [&previous], |row| row.get(0),
            ).optional()?;
            if let Some(anchors) = &anchors {
                ensure!(
                    !(previous.as_ref().is_some_and(|p| anchors.contains(p))
                        || previous.is_some() && anchors.is_empty() && previous.as_deref() != Some(cursor)),
                    "scan anchors do not continue cursor"
                );
            }
            if local {
                self.db.execute("UPDATE metadata SET value=CAST(value AS INTEGER)+1 WHERE key='reorg_epoch'", [])?;
            }
            for update in reward_updates.iter().chain(&reward_spends) {
                ensure!(accepted.contains(field(update,"txid")?) && anchors.as_ref().is_some_and(|a|a.iter().any(|anchor|update["anchor"]==*anchor)),"reward update lacks accepted scan origin");
            }
            self.adopt_accepted_fifty_variants(&accepted)?;
            ensure!(reward_updates.is_empty() && reward_spends.is_empty(), "legacy reward updates unsupported; Fifty2 required");
            self.confirm_accepted(&accepted, cursor, anchors.as_deref(), &fifty_events)?;
            if let Some(anchors) = &anchors
                && !anchors.is_empty() {
                self.db.execute(
                    "DELETE FROM wallet_recovery_cells WHERE anchor IN(SELECT anchor FROM scan_history ORDER BY rowid DESC LIMIT -1 OFFSET ?)",
                    [(MAX_SCAN_HISTORY_ANCHORS - anchors.len()) as i64],
                )?;
            }
            self.archive_spent(&spent, cursor)?;
            self.archive_hints(&hints, cursor, &upserts)?;
            self.apply_wallet_cells(&upserts, &spent)?;
            for job in &jobs {
                self.save_job(field(job, "job_id")?, &job["manifest"], field(job, "discovered_txid")?, job["discovered_anchor"].as_str())?;
            }
            if let Some(details) = batch.get("scan_anchor_details").filter(|value| !value.is_null()) {
                let details = details.as_array().context("snapshot details array")?;
                let actual = details.iter().map(|detail| Ok(field(detail, "anchor")?.to_owned())).collect::<Result<Vec<_>>>()?;
                ensure!(anchors.as_ref() == Some(&actual), "snapshot details differ from scan anchors");
                if let (Some(previous), Some(first)) = (previous.as_deref(), details.first()) {
                    ensure!(first["previous_anchor"] == previous, "snapshot details do not continue cursor");
                }
                let now = batch["now"].as_i64().unwrap_or_else(|| crate::config::now() as i64);
                self.advance_snapshots(details, now)?;
            }
            for update in &fifty_updates {
                ensure!(accepted.contains(field(update,"txid")?) && anchors.as_ref().is_some_and(|a| a.iter().any(|anchor| update["anchor"] == *anchor)), "Fifty update lacks accepted scan origin");
            }
            for event in &fifty_events {ensure!(accepted.contains(field(event,"txid")?) && anchors.as_ref().is_some_and(|a| a.iter().any(|a|event["accepting_block"]==*a)),"Fifty cells lack accepted origin");}
            self.apply_fifty_cells(&fifty_events)?;
            self.apply_fifty_updates(&fifty_updates)?;
            let affected = local || self.reorg_epoch()? != before || previous_epoch.is_some_and(|epoch| epoch != before);
            self.record_scan(previous.as_deref(), cursor, anchors.as_deref(), affected)?;
            self.reconcile_fifty_ancestors()?;
            self.prune_fifty_history()?;
            self.set_cursor(cursor)?;
            Ok(())
        })
    }
}
