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
        let used:i64=self.db.query_row("SELECT (SELECT coalesce(sum(length(CAST(payload AS BLOB))),0) FROM reports)+(SELECT coalesce(sum(length(CAST(payload AS BLOB))),0) FROM wallet_transactions)",[],|r|r.get(0))?;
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
        let rows=self.rows("SELECT a.txid,a.output_index,a.cell FROM wallet_recovery_cells a WHERE NOT EXISTS(SELECT 1 FROM wallet_cells c WHERE c.txid=a.txid AND c.output_index=a.output_index) UNION ALL SELECT txid,output_index,cell FROM wallet_cells ORDER BY txid,output_index",[])?;
        rows.iter()
            .map(|r| Ok(serde_json::from_str(field(r, "cell")?)?))
            .collect()
    }
    pub(super) fn wallet_identity(cell: &Value) -> Value {
        // Presence is part of immutable identity: absent fields never silently
        // turn into explicit nulls. Optional proof extensions are retained and
        // checked by the generic merge instead of naming a publication format.
        json!(
            [
                "/asset",
                "/amount_raw",
                "/utxoEntry/amount",
                "/utxoEntry/scriptPublicKey",
                "/utxoEntry/covenantId",
                "/utxoEntry/isCoinbase"
            ]
            .map(|path| json!([cell.pointer(path).is_some(), cell.pointer(path)]))
        )
    }

    pub(super) fn archive_spent(&self, spent: &[Value], anchor: &str) -> Result<()> {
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
            let bytes:i64=self.db.query_row("SELECT coalesce(sum(length(CAST(anchor AS BLOB))+coalesce(length(CAST(previous_anchor AS BLOB)),0)+length(CAST(epoch AS TEXT))+17),0) FROM scan_history",[],|r|r.get(0))?;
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
            self.adopt_accepted_report_variants(&accepted)?;
            self.adopt_accepted_fifty_variants(&accepted)?;
            self.apply_reward_updates(&reward_updates)?;
            self.apply_reward_spends(&reward_spends)?;
            self.reconcile_reward_attempts()?;
            self.confirm_accepted(&accepted, cursor, anchors.is_some())?;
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
            self.prune_fifty_history()?;
            self.set_cursor(cursor)?;
            Ok(())
        })
    }

    /// Intersect once with the small local outbox instead of executing two
    /// updates per unrelated accepted DAG transaction. Unchanged confirmations
    /// must not invalidate recovery proofs through the epoch triggers.
    fn confirm_accepted(
        &self,
        accepted: &BTreeSet<String>,
        cursor: &str,
        track_anchors: bool,
    ) -> Result<()> {
        if accepted.is_empty() {
            return Ok(());
        }
        let mut confirmed = BTreeSet::new();
        for row in self.rows(
            "SELECT job_id,round_index,txid,payload,status FROM reports",
            [],
        )? {
            let txid = match row["txid"].as_str() {
                Some(txid) => Some(txid.to_owned()),
                None => {
                    let payload: Value = serde_json::from_str(field(&row, "payload")?)?;
                    payload["txid"].as_str().map(str::to_owned)
                }
            };
            if let Some(txid) = txid.filter(|txid| accepted.contains(txid)) {
                if row["status"] != "confirmed" || row["txid"].is_null() {
                    self.db.execute(
                        "UPDATE reports SET status='confirmed',txid=?,last_error=NULL WHERE job_id=? AND round_index=?",
                        params![txid, field(&row, "job_id")?, integer(&row["round_index"])?],
                    )?;
                }
                confirmed.insert(txid);
            }
        }
        for row in self.rows("SELECT txid,status FROM wallet_transactions", [])? {
            let txid = field(&row, "txid")?;
            if accepted.contains(txid) {
                if row["status"] != "confirmed" {
                    self.db.execute(
                        "UPDATE wallet_transactions SET status='confirmed' WHERE txid=?",
                        [txid],
                    )?;
                }
                confirmed.insert(txid.to_owned());
            }
        }
        if track_anchors && !confirmed.is_empty() {
            let mut markers = self.confirmation_anchors()?;
            for txid in confirmed {
                // Keep the first observed confirmation until a verified reorg
                // explicitly invalidates it; replay cannot move finality ahead.
                markers.entry(txid).or_insert_with(|| cursor.to_owned());
            }
            self.set_confirmation_anchors(&markers)?;
        }
        Ok(())
    }

    fn advance_snapshots(&self, details: &[Value], now: i64) -> Result<()> {
        ensure!(
            details.len() <= MAX_SCAN_HISTORY_ANCHORS,
            "too many snapshot details"
        );
        let mut previous = None;
        for d in details {
            let o = d.as_object().context("snapshot detail object")?;
            ensure!(
                o.len() == 3
                    && o.contains_key("anchor")
                    && o.contains_key("previous_anchor")
                    && o.contains_key("accepted_at_ms"),
                "invalid snapshot detail"
            );
            let a = text(field(d, "anchor")?, "anchor")?;
            let p = text(field(d, "previous_anchor")?, "predecessor")?;
            ensure!(integer(&d["accepted_at_ms"])? >= 0, "negative timestamp");
            if let Some(prev) = previous {
                ensure!(p == prev, "noncontiguous snapshot details");
            }
            previous = Some(a);
        }
        let mut times: Value = serde_json::from_str(
            &self
                .meta("scan_anchor_times")?
                .unwrap_or_else(|| "{}".into()),
        )?;
        for d in details {
            times[field(d, "anchor")?] = d["accepted_at_ms"].clone();
        }
        let mut total_snapshots = 0usize;
        for job in self.jobs()? {
            total_snapshots += job["round_snapshots"]
                .as_object()
                .map_or(0, |map| map.len());
            let (Some(origin), Some(cursor)) = (
                job["discovered_anchor"].as_str(),
                job["snapshot_cursor"].as_str(),
            ) else {
                continue;
            };
            let rows = if let Some(i) = details.iter().position(|d| d["anchor"] == cursor) {
                &details[i + 1..]
            } else if details
                .first()
                .is_some_and(|d| d["previous_anchor"] == cursor)
            {
                details
            } else {
                continue;
            };
            let t = &job["manifest"]["time"];
            let start = integer(&t["start"])?;
            let step = integer(&t["step"])?;
            let last = (integer(&t["end"])? - start - 1) / step;
            let deadline = t["deadline"].as_i64().unwrap_or(step.min(120));
            let earliest = 0.max((now - start - deadline).div_euclid(step) + 1);
            let mut snapshots = job["round_snapshots"]
                .as_object()
                .context("snapshot map")?
                .clone();
            snapshots.retain(|k, _| k.parse::<i64>().is_ok_and(|i| i >= earliest));
            let old_snapshot_count = job["round_snapshots"]
                .as_object()
                .map_or(0, |map| map.len());
            let mut progress = integer(&job["snapshot_progress"])?;
            for d in rows {
                let largest = last
                    .min((integer(&d["accepted_at_ms"])? - start * 1000).div_euclid(step * 1000));
                for index in (progress + 1).max(earliest)..=largest {
                    let before = times
                        .get(field(d, "previous_anchor")?)
                        .context("snapshot predecessor timestamp missing")?;
                    snapshots.insert(index.to_string(),json!({"job_id":job["job_id"],"round":index,"scheduled_at_ms":(start+index*step)*1000,"job_anchor":origin,"eligibility_anchor":d["previous_anchor"],"crossing_anchor":d["anchor"],"snapshot_at_ms":before,"crossing_at_ms":d["accepted_at_ms"]}));
                    ensure!(
                        snapshots.len() as i64 <= self.limits["max_reports"],
                        "snapshot count exceeds bound"
                    );
                }
                progress = progress.max(largest);
            }
            if let Some(last) = rows.last() {
                total_snapshots = total_snapshots - old_snapshot_count + snapshots.len();
                let raw = canonical(&Value::Object(snapshots))?;
                ensure!(
                    raw.len() as i64 <= self.limits["max_report_bytes"],
                    "snapshot bytes exceed bound"
                );
                self.db.execute("UPDATE jobs SET round_snapshots=?,snapshot_cursor=?,snapshot_progress=? WHERE job_id=?",params![raw,field(last,"anchor")?,progress,field(&job,"job_id")?])?;
            }
        }
        if !details.is_empty() {
            let mut order = self
                .rows("SELECT anchor FROM scan_history ORDER BY rowid", [])?
                .iter()
                .map(|r| field(r, "anchor").map(str::to_owned))
                .collect::<Result<Vec<_>>>()?;
            order.extend(
                details
                    .iter()
                    .map(|d| d["anchor"].as_str().unwrap().to_owned()),
            );
            let keep = order
                .into_iter()
                .rev()
                .take(MAX_SCAN_HISTORY_ANCHORS)
                .collect::<BTreeSet<_>>();
            times
                .as_object_mut()
                .context("anchor time map")?
                .retain(|k, _| keep.contains(k));
            self.set_meta("scan_anchor_times", &canonical(&times)?)?;
        }
        ensure!(
            total_snapshots as i64 <= self.limits["max_reports"],
            "round snapshot count exceeds bound"
        );
        Ok(())
    }
    pub(super) fn rewind_snapshots(&self, removed: &[String], ancestor: &str) -> Result<()> {
        let removed = removed.iter().map(String::as_str).collect::<BTreeSet<_>>();
        for j in self.jobs()? {
            if j["discovered_anchor"]
                .as_str()
                .is_some_and(|a| removed.contains(a))
            {
                self.db.execute("UPDATE jobs SET discovered_anchor=NULL,snapshot_cursor=NULL,round_snapshots='{}',snapshot_progress=-1 WHERE job_id=?",[field(&j,"job_id")?])?;
            } else if !j["discovered_anchor"].is_null() {
                let mut snapshots = j["round_snapshots"]
                    .as_object()
                    .context("snapshot map")?
                    .clone();
                snapshots.retain(|_, v| {
                    !["eligibility_anchor", "crossing_anchor"]
                        .iter()
                        .any(|k| v[k].as_str().is_some_and(|a| removed.contains(a)))
                });
                let progress = snapshots
                    .keys()
                    .filter_map(|k| k.parse::<i64>().ok())
                    .max()
                    .unwrap_or(-1);
                self.db.execute("UPDATE jobs SET round_snapshots=?,snapshot_cursor=?,snapshot_progress=? WHERE job_id=?",params![canonical(&Value::Object(snapshots))?,ancestor,progress,field(&j,"job_id")?])?;
            }
        }
        if let Some(raw) = self.meta("scan_anchor_times")? {
            let mut times: Value = serde_json::from_str(&raw)?;
            times
                .as_object_mut()
                .context("time map")?
                .retain(|k, _| !removed.contains(k.as_str()));
            self.set_meta("scan_anchor_times", &canonical(&times)?)?;
        }
        Ok(())
    }
    pub fn prune_expired(&self, now: i64) -> Result<usize> {
        let before_changes = self.db.total_changes();
        let removed = self.write(|| {
            let mut removed = 0;
            let anchors = self.confirmation_anchors()?;
            let history = self
                .rows("SELECT anchor FROM scan_history", [])?
                .iter()
                .map(|r| field(r, "anchor").map(str::to_owned))
                .collect::<Result<BTreeSet<_>>>()?;
            let scanner =
                !history.is_empty() || self.meta("reorg_baseline_ready")?.as_deref() == Some("0");
            let final_tx = |tx: Option<&str>| {
                !scanner || tx.is_some_and(|t| anchors.get(t).is_some_and(|a| !history.contains(a)))
            };
            for r in self.wallet_transactions(Some(&["confirmed", "expired"]))? {
                if r["status"] == "expired" || final_tx(r["txid"].as_str()) {
                    self.retain_stake_descriptor(&r["payload"])?;
                    self.db.execute(
                        "DELETE FROM wallet_transactions WHERE txid=?",
                        [field(&r, "txid")?],
                    )?;
                }
            }
            let mut reports_by_job: BTreeMap<String, Vec<Value>> = BTreeMap::new();
            for report in self.reports("WHERE status IN ('confirmed','expired')")? {
                reports_by_job
                    .entry(field(&report, "job_id")?.to_owned())
                    .or_default()
                    .push(report);
            }
            for j in self.jobs()? {
                let t = &j["manifest"]["time"];
                let step = integer(&t["step"])?;
                let deadline = t["deadline"].as_i64().unwrap_or(step.min(120));
                let id = field(&j, "job_id")?;
                for r in reports_by_job.remove(id).unwrap_or_default() {
                    let tx = r["txid"].as_str().or_else(|| r["payload"]["txid"].as_str());
                    if now >= integer(&t["start"])? + integer(&r["round_index"])? * step + deadline
                        && (r["status"] == "expired" || final_tx(tx))
                    {
                        self.retain_stake_descriptor(&r["payload"])?;
                        self.db.execute(
                            "DELETE FROM reports WHERE job_id=? AND round_index=?",
                            params![id, integer(&r["round_index"])?],
                        )?;
                    }
                }
                if now > integer(&t["end"])? + deadline {
                    let count: i64 = self.db.query_row(
                        "SELECT count(*) FROM reports WHERE job_id=?",
                        [id],
                        |r| r.get(0),
                    )?;
                    if count == 0 {
                        self.db.execute("DELETE FROM jobs WHERE job_id=?", [id])?;
                        removed += 1;
                    }
                }
            }
            let retained = self.retained_txids()?;
            let markers = anchors
                .into_iter()
                .filter(|(t, _)| retained.contains(t))
                .collect();
            self.set_confirmation_anchors(&markers)?;
            self.prune_reward_history()?;
            Ok(removed)
        })?;
        if self.db.total_changes() != before_changes {
            self.compact()?;
        }
        Ok(removed)
    }
}
