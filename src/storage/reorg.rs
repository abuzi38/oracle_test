use super::*;
impl Store {
    pub fn recovery_snapshot(&self) -> Result<Value> {
        if !self.db.is_autocommit() {
            return self.snapshot();
        }
        self.db.execute_batch("BEGIN")?;
        let result = self.snapshot();
        self.db.execute_batch("ROLLBACK")?;
        result
    }
    fn snapshot(&self) -> Result<Value> {
        let mut s = json!({"epoch":self.reorg_epoch()?,"cursor":self.get_cursor()?});
        for (t, o) in [
            ("fifty_variants", "txid"),
            ("fifty_conflicts", "txid,anchor"),
            ("fifty_cells", "txid,output_index"),
            ("fifty_receipts", "job_id,node_key,txid"),
            ("fifty_heads", "job_id"),
            ("fifty_events", "sequence"),
            ("fifty_observations", "job_id,node_key"),
            ("fifty_admissions", "job_id,node_key,txid"),
            ("jobs", "job_id"),
            ("reports", "job_id,round_index"),
            ("wallet_transactions", "txid"),
            ("metadata", "key"),
            ("reward_heads", "payment_id"),
            ("reward_claims", "payment_id,node_key"),
            ("reward_events", "rowid"),
            ("reward_attempts", "txid"),
            ("reward_spends", "input_txid,input_index"),
            ("wallet_recovery_cells", "txid,output_index"),
        ] {
            s[t] = json!(self.rows(&format!("SELECT * FROM {t} ORDER BY {o}"), [])?);
        }
        // Archive writes increment reorg_epoch through the same SQL triggers.
        // Snapshot counters avoid materializing every historical compressed result.
        s["fifty_archive"] = json!({
        "count":self.db.query_row("SELECT count(*) FROM fifty_closed_archive",
        [

        ],
        |r|r.get::<_,
        i64>(0))?,
        "bytes":self.db.query_row("SELECT coalesce(sum(length(record)),0) FROM fifty_closed_archive",
        [

        ],
        |r|r.get::<_,
        i64>(0))?
        });
        s["wallet_cells"] = json!(self.wallet_cells()?);
        s["fifty_retired"] = self.retired_summary()?;
        s["history"] = json!(self.rows(
            "SELECT rowid AS position,* FROM scan_history ORDER BY rowid",
            []
        )?);
        s["fingerprint"] = json!(hex::encode(Sha256::digest(canonical(&s)?.as_bytes())));
        Ok(s)
    }
    fn validate_reorg(
        &self,
        start: &str,
        removed: &[String],
        ancestor: &str,
        strict: bool,
    ) -> Result<()> {
        text(start, "reorg start")?;
        text(ancestor, "reorg ancestor")?;
        ensure!(
            !removed.is_empty()
                && removed.len() <= MAX_SCAN_HISTORY_ANCHORS
                && removed.iter().collect::<BTreeSet<_>>().len() == removed.len()
                && removed[0] == start
                && !removed.iter().any(|a| a == ancestor),
            "invalid removed anchor sequence"
        );
        for a in removed {
            text(a, "removed anchor")?;
        }
        ensure!(
            self.meta("reorg_baseline_ready")?.as_deref() == Some("1"),
            "legacy reorg baseline unproven; manual recovery required"
        );
        ensure!(
            self.get_cursor()?.as_deref() == Some(start),
            "reorg cursor changed"
        );
        let rows = self.rows(
            "SELECT rowid AS position,* FROM scan_history ORDER BY rowid",
            [],
        )?;
        ensure!(
            rows.last().is_some_and(|r| r["anchor"] == start),
            "reorg journal tip unavailable"
        );
        let position = rows
            .iter()
            .position(|r| r["anchor"] == ancestor)
            .context("reorg ancestor history unavailable")?;
        let suffix = rows[position + 1..]
            .iter()
            .rev()
            .map(|r| r["anchor"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        ensure!(suffix == removed, "reorg does not match journal tip");
        let epoch = self.reorg_epoch()?;
        if strict {
            for r in &rows[position..] {
                ensure!(
                    r["epoch"] == epoch && r["affected"] == 0,
                    "reorg touches local state epoch; verified recovery required"
                );
            }
        }
        let by_anchor = rows
            .iter()
            .map(|row| Ok((field(row, "anchor")?, row)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        let mut current = start;
        for a in removed {
            let r = by_anchor.get(current).context("missing reorg history")?;
            ensure!(current == a, "noncontiguous reorg");
            current = r["previous_anchor"]
                .as_str()
                .context("missing reorg predecessor")?;
        }
        ensure!(current == ancestor, "noncontiguous ancestor");
        Ok(())
    }
    pub fn recover_reorg(&self, start: &str, removed: &[String], ancestor: &str) -> Result<String> {
        self.write(|| {
            self.validate_reorg(start, removed, ancestor, true)?;
            self.rewind_fifty(removed)?;
            for a in removed {
                self.db
                    .execute("DELETE FROM scan_history WHERE anchor=?", [a])?;
            }
            self.set_cursor(ancestor)?;
            Ok(ancestor.into())
        })
    }
    /// The caller must verify every wallet candidate and retained transaction against
    /// the synchronized own node. The snapshot detects intervening database writes;
    /// it is not an ownership proof or a substitute for RPC verification.
    pub fn recover_reorg_verified(
        &self,
        start: &str,
        removed: &[String],
        ancestor: &str,
        snapshot: &Value,
        verified_wallet: &[Value],
        unconfirmed: &[String],
    ) -> Result<String> {
        ensure!(
            verified_wallet.len() as i64 <= self.limits["max_wallet_cells"],
            "verified wallet limit"
        );
        ensure!(
            unconfirmed.len() as i64 <= self.limits["max_reports"],
            "unconfirmed transaction limit"
        );
        for t in unconfirmed {
            text(t, "unconfirmed transaction")?;
        }
        self.write(|| {
            ensure!(self.snapshot()? == *snapshot, "recovery state changed; discard RPC proofs and retry");
            self.validate_reorg(start, removed, ancestor, false)?;
            let removed_set = removed.iter().collect::<BTreeSet<_>>();
            let mut uncertain = unconfirmed.iter().cloned().collect::<BTreeSet<_>>();
            // Missing live inputs do not prove a removed confirmation remains
            // accepted. Keep every affected immutable transaction reserved until
            // independent reconciliation establishes its current chain state.
            let confirmation_anchors = self.confirmation_anchors()?;
            for (txid, anchor) in &confirmation_anchors {
                if removed_set.contains(anchor) {
                    uncertain.insert(txid.clone());
                }
            }
            // RPC reconciliation may have observed confirmation before the DAG
            // scanner could attach an accepting anchor. Such unmarked receipts
            // cannot prove their confirmation survived this reorganization.
            for row in self.rows("SELECT txid FROM wallet_transactions WHERE status='confirmed' UNION SELECT txid FROM reports WHERE status='confirmed' AND txid IS NOT NULL", [])? {
                let txid = field(&row, "txid")?;
                if !confirmation_anchors.contains_key(txid) {
                    uncertain.insert(txid.to_owned());
                }
            }
            for row in self.reports("WHERE status='confirmed' AND txid IS NULL")? {
                if let Some(txid) = row["payload"]["txid"].as_str()
                    && !confirmation_anchors.contains_key(txid) {
                    uncertain.insert(txid.to_owned());
                }
            }
            let known = self.wallet_candidates()?.into_iter()
                .map(|cell| Ok((point(&cell)?, cell)))
                .collect::<Result<BTreeMap<_, _>>>()?;
            let mut restored = BTreeSet::new();
            for cell in verified_wallet {
                let outpoint = point(cell)?;
                ensure!(restored.insert(outpoint.clone()), "duplicate verified wallet candidate");
                let old = known.get(&outpoint).context("unknown verified wallet candidate")?;
                ensure!(Self::wallet_identity(cell) == Self::wallet_identity(old)
                    && cell["utxoEntry"]["isCoinbase"] == false, "verified wallet identity changed");
            }
            let retained = self.retained_txids()?;
            ensure!(uncertain.iter().all(|txid| retained.contains(txid)), "unconfirmed transaction not retained in outbox");
            let abandoned = self.wallet_cells()?.into_iter()
                .filter(|cell| point(cell).is_ok_and(|point| !restored.contains(&point)))
                .map(|cell| cell["outpoint"].clone()).collect::<Vec<_>>();
            for (txid, index) in &restored {
                self.db.execute("DELETE FROM wallet_recovery_cells WHERE txid=? AND output_index=?", params![txid, index])?;
            }
            self.archive_spent(&abandoned, ancestor)?;
            self.db.execute("DELETE FROM wallet_cells", [])?;
            self.apply_wallet_cells(verified_wallet, &[])?;
            for txid in &uncertain {
                self.db.execute("UPDATE wallet_transactions SET status='submitted' WHERE txid=? AND status='confirmed'", [txid])?;
                self.db.execute("UPDATE reports SET status='submitted' WHERE txid=? AND status='confirmed'", [txid])?;
            }
            for report in self.reports("WHERE txid IS NULL AND status='confirmed'")? {
                if let Some(txid) = report["payload"]["txid"].as_str()
                    && uncertain.contains(txid) {
                    self.db.execute("UPDATE reports SET status='submitted',txid=? WHERE job_id=? AND round_index=?", params![txid, field(&report, "job_id")?, integer(&report["round_index"])?])?;
                }
            }
            for anchor in removed {
                self.db.execute("UPDATE wallet_recovery_cells SET anchor=? WHERE anchor=?", params![ancestor, anchor])?;
            }
            let markers = confirmation_anchors.into_iter()
                .filter(|(txid, _)| !uncertain.contains(txid)).collect();
            self.set_confirmation_anchors(&markers)?;
            for anchor in removed {
                self.db.execute("DELETE FROM scan_history WHERE anchor=?", [anchor])?;
            }
            self.rewind_fifty(removed)?;
            self.rewind_snapshots(removed, ancestor)?;
            self.set_cursor(ancestor)?;
            Ok(ancestor.into())
        })
    }
}
