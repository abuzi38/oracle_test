use super::*;
impl Store {
    pub fn wallet_cells(&self) -> Result<Vec<Value>> {
        self.rows(
            "SELECT cell FROM wallet_cells ORDER BY txid,output_index",
            [],
        )?
        .iter()
        .map(|r| Ok(serde_json::from_str(field(r, "cell")?)?))
        .collect()
    }
    pub(super) fn wallet_usage(&self) -> Result<(i64, i64, i64)> {
        if self.limits["max_wallet_cells"] == i64::MAX
            && self.limits["max_wallet_bytes"] == i64::MAX
        {
            // No aggregate budget is enabled; avoid scanning both histories.
            return Ok((0, 0, 0));
        }
        Ok(self.db.query_row(
            concat!(
"SELECT (SELECT count(*) FROM wallet_cells),(SELECT count(*) FROM wallet_recovery_cells),(SELECT ",
"coalesce(sum(length(CAST(cell AS BLOB))),0) FROM wallet_cells)+(SELECT coalesce(sum(length(CAST(cell AS ",
"BLOB))),0) FROM wallet_recovery_cells)"
),
            [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?)
    }
    pub(super) fn apply_wallet_cells(&self, upserts: &[Value], spent: &[Value]) -> Result<usize> {
        for p in spent {
            let (t, i) = point(p)?;
            self.db.execute(
                "DELETE FROM wallet_cells WHERE txid=? AND output_index=?",
                params![t, i],
            )?;
        }
        if upserts.is_empty() {
            return Ok(0);
        }
        let mut inserted = 0;
        let (mut live_count, _, mut used_bytes) = self.wallet_usage()?;
        for cell in upserts {
            let (t, i) = point(cell)?;
            let raw = canonical(cell)?;
            ensure!(raw.len() <= 32768, "wallet cell too large");
            let old: Option<String> = self
                .db
                .query_row(
                    "SELECT cell FROM wallet_cells WHERE txid=? AND output_index=?",
                    params![t, i],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(old) = old {
                if old == raw {
                    continue;
                }
                let mut retained: Value = serde_json::from_str(&old)?;
                let recorded_identity = Self::wallet_identity(&retained);
                let incoming_identity = Self::wallet_identity(cell);
                for (index, field) in [
                    "asset",
                    "amount_raw",
                    "utxoEntry.amount",
                    "utxoEntry.scriptPublicKey",
                    "utxoEntry.covenantId",
                    "utxoEntry.isCoinbase",
                ]
                .iter()
                .enumerate()
                {
                    ensure!(
                        recorded_identity[index] == incoming_identity[index],
                        "wallet outpoint identity changed: {}",
                        field
                    );
                }
                // Acceptance DAA is an observation of the current chain view,
                // not part of an immutable transaction output. Preserve every
                // other recorded field, including future proof extensions;
                // contradictory extensions must never be silently overwritten.
                let incoming = cell.as_object().context("wallet cell object required")?;
                let target = retained
                    .as_object_mut()
                    .context("stored wallet cell object required")?;
                for (key, value) in incoming {
                    if key == "utxoEntry" {
                        let entry = value.as_object().context("wallet entry object required")?;
                        let previous = target
                            .get_mut(key)
                            .and_then(Value::as_object_mut)
                            .context("stored wallet entry object required")?;
                        for (field, observation) in entry {
                            if field == "covenantId"
                                && observation.is_null()
                                && !previous.contains_key(field)
                            {
                                // Equivalent absence must not rewrite a retained legacy proof.
                                continue;
                            }
                            if field == "blockDaaScore" {
                                crate::config::uint(observation)?;
                            } else if let Some(recorded) = previous.get(field) {
                                ensure!(
                                    recorded == observation,
                                    "wallet observation metadata changed"
                                );
                            } else {
                                ensure!(!observation.is_null(), "wallet metadata presence changed");
                            }
                            previous.insert(field.clone(), observation.clone());
                        }
                    } else {
                        if let Some(recorded) = target.get(key) {
                            ensure!(recorded == value, "wallet observation metadata changed");
                        } else {
                            ensure!(!value.is_null(), "wallet metadata presence changed");
                        }
                        target.insert(key.clone(), value.clone());
                    }
                }
                let refreshed = canonical(&retained)?;
                if refreshed == old {
                    continue;
                }
                ensure!(refreshed.len() <= 32768, "wallet cell too large");
                used_bytes = used_bytes
                    .checked_sub(old.len() as i64)
                    .and_then(|bytes| bytes.checked_add(refreshed.len() as i64))
                    .context("wallet byte accounting overflow")?;
                ensure!(
                    used_bytes <= self.limits["max_wallet_bytes"],
                    "wallet byte limit reached"
                );
                self.db.execute(
                    "UPDATE wallet_cells SET cell=? WHERE txid=? AND output_index=?",
                    params![refreshed, t, i],
                )?;
                continue;
            }
            ensure!(
                live_count < self.limits["max_wallet_cells"],
                "wallet cell count limit reached"
            );
            used_bytes = used_bytes
                .checked_add(raw.len() as i64)
                .context("wallet byte accounting overflow")?;
            ensure!(
                used_bytes <= self.limits["max_wallet_bytes"],
                "wallet byte limit reached"
            );
            live_count += 1;
            self.db
                .execute("INSERT INTO wallet_cells VALUES(?,?,?)", params![t, i, raw])?;
            inserted += 1;
        }
        Ok(inserted)
    }
    pub fn import_wallet_cells(&self, cells: &[Value]) -> Result<usize> {
        self.write(|| self.apply_wallet_cells(cells, &[]))
    }
}
