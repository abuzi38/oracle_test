use super::*;
impl Store {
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
                let reversible_conflict: bool = self.db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM fifty_conflicts f JOIN scan_history h ON h.anchor=f.anchor WHERE f.txid=?)",
                    [field(&r, "txid")?], |row| row.get(0),
                )?;
                if !reversible_conflict && (r["status"] == "expired" || final_tx(r["txid"].as_str())) {
                    self.retain_stake_descriptor(&r["payload"])?;
                    self.db.execute(
                        "DELETE FROM wallet_transactions WHERE txid=?",
                        [field(&r, "txid")?],
                    )?;
                }
            }
            // These links have no foreign key. Keep them while either the live
            // financial journal or any signed repair variant still needs them.
            for table in ["fifty_receipts", "fifty_admissions"] {
                self.db.execute(
                    &format!(
                        "DELETE FROM {table} WHERE NOT EXISTS \
                         (SELECT 1 FROM wallet_transactions w WHERE w.txid={table}.txid) \
                         AND NOT EXISTS \
                         (SELECT 1 FROM fifty_variants v WHERE v.txid={table}.txid)"
                    ),
                    [],
                )?;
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
            Ok(removed)
        })?;
        if self.db.total_changes() != before_changes {
            self.compact()?;
        }
        Ok(removed)
    }
}
