use super::*;
impl Store {
    /// Intersect once with the small local outbox instead of executing two
    /// updates per unrelated accepted DAG transaction. Unchanged confirmations
    /// must not invalidate recovery proofs through the epoch triggers.
    pub(super) fn confirm_accepted(
        &self,
        accepted: &BTreeSet<String>,
        cursor: &str,
        anchors: Option<&[String]>,
        events: &[Value],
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
        if anchors.is_some() && !confirmed.is_empty() {
            let mut markers = self.confirmation_anchors()?;
            for txid in confirmed {
                let fifty: bool = self.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM fifty_receipts WHERE txid=?1) OR EXISTS(SELECT 1 FROM fifty_admissions WHERE txid=?1)",
                    [&txid], |row| row.get(0),
                )?;
                if fifty {
                    let matching: Vec<_> = events
                        .iter()
                        .filter(|event| event["txid"] == txid)
                        .collect();
                    ensure!(
                        matching.len() == 1,
                        "Fifty confirmation requires exact accepted event"
                    );
                    let event = matching[0];
                    let anchor = field(event, "accepting_block")?;
                    ensure!(
                        anchors.is_some_and(|anchors| anchors.iter().any(|a| a == anchor)),
                        "Fifty confirmation anchor outside accepted scan"
                    );
                    let native: kaspa_consensus_core::tx::Transaction =
                        crate::chain::rpc::to_native_transaction(&event["transaction"])?
                            .try_into()?;
                    ensure!(
                        native.id().to_string() == txid,
                        "Fifty accepted transaction identity differs"
                    );
                    // A batch may end after the block which actually accepted
                    // this transaction. Only its actual origin survives an
                    // unrelated reorganization of that later batch suffix.
                    markers.insert(txid, anchor.to_owned());
                } else {
                    // Preserve the compatible ordinary-operator scan boundary.
                    markers.entry(txid).or_insert_with(|| cursor.to_owned());
                }
            }
            self.set_confirmation_anchors(&markers)?;
        }
        Ok(())
    }

    pub(super) fn advance_snapshots(&self, details: &[Value], now: i64) -> Result<()> {
        if details.is_empty() {
            return Ok(());
        }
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
                    snapshots.insert(
                        index.to_string(),
                        json!({
                        "job_id":job[
                        "job_id"
                        ],
                        "round":index,
                        "scheduled_at_ms":(start+index*step)*1000,
                        "job_anchor":origin,
                        "eligibility_anchor":d[
                        "previous_anchor"
                        ],
                        "crossing_anchor":d[
                        "anchor"
                        ],
                        "snapshot_at_ms":before,
                        "crossing_at_ms":d[
                        "accepted_at_ms"
                        ]
                        }),
                    );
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
}
