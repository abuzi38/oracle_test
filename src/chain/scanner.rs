//! Scanner rules of the pinned node profile.
use super::*;
impl Chain {
    fn block(&mut self, hash: &str) -> Result<Value> {
        hex32(&json!(hash))?;
        if let Some(v) = self.cache.get(hash) {
            return Ok(v.body.clone());
        }
        let v = self
            .rpc
            .call("getBlock", &json!({"hash":hash,"includeTransactions":true}))?["block"]
            .clone();
        ensure!(v.is_object(), "DAG block body unavailable/pruned");
        ensure!(
            v["verboseData"]["hash"] == hash,
            "DAG block identity differs"
        );
        let bytes = serde_json::to_vec(&v)?.len();
        ensure!(
            bytes <= self.limits.max_block_bytes,
            "DAG body exceeds capacity"
        );
        while bytes > self.limits.max_cache_bytes - self.cache_bytes {
            let key = self
                .order
                .pop_front()
                .context("block cache accounting failed")?;
            if let Some(old) = self.cache.remove(&key) {
                self.cache_bytes -= old.bytes;
            }
        }
        self.cache_bytes += bytes;
        self.cache.insert(
            hash.into(),
            CachedBlock {
                body: v.clone(),
                bytes,
            },
        );
        self.order.push_back(hash.into());
        Ok(v)
    }
    fn reorganization(
        &self,
        cursor: &str,
        removed: &Value,
        added: &Value,
    ) -> Result<Reorganization> {
        let removed = hashes(removed)?;
        let added = hashes(added)?;
        ensure!(
            !removed.is_empty()
                && removed.len() <= self.limits.max_reorg_anchors
                && removed[0] == cursor,
            "invalid or excessive reorganization removal path"
        );
        ensure!(
            removed.iter().all(|h| !added.contains(h)),
            "reorganization paths overlap"
        );
        let mut ancestor = String::new();
        for (i, h) in removed.iter().enumerate() {
            let meta = self.header(h, false)?;
            let parent = hex32(&meta["previous_anchor"])?;
            if i + 1 < removed.len() {
                ensure!(parent == removed[i + 1], "removed parent chain differs");
            }
            ancestor = parent.into();
        }
        ensure!(
            !removed.contains(&ancestor) && !added.contains(&ancestor),
            "ancestor overlaps changed paths"
        );
        self.header(&ancestor, false)?;
        if let Some(first) = added.first() {
            ensure!(
                self.header(first, false)?["previous_anchor"] == ancestor,
                "added branch ancestor differs"
            );
        }
        Ok(Reorganization {
            removed,
            added,
            ancestor,
            cursor: cursor.into(),
        })
    }
    pub fn validate_reorg(&self, r: &Reorganization) -> Result<Reorganization> {
        self.state()?;
        let v = self.rpc.call(
            "getVirtualChainFromBlock",
            &json!({"startHash":r.cursor,"includeAcceptedTransactionIds":false}),
        )?;
        // A well-formed fresh snapshot can show the original cursor selected
        // again. Discard the obsolete removal proof; never apply its rewind.
        if hashes(&v["removedChainBlockHashes"])?.is_empty() {
            hashes(&v["addedChainBlockHashes"])?;
            return Err(ScanViewChanged {
                reason: "reorganization disappeared during validation",
            }
            .into());
        }
        let fresh = self.reorganization(
            &r.cursor,
            &v["removedChainBlockHashes"],
            &v["addedChainBlockHashes"],
        )?;
        if fresh.removed != r.removed || fresh.ancestor != r.ancestor {
            return Err(ScanViewChanged {
                reason: "reorganization changed during validation",
            }
            .into());
        }
        Ok(fresh)
    }
    pub fn scan_events(&mut self, cursor: Option<&str>) -> Result<Scan> {
        let result = self.scan_snapshot(cursor);
        if result.is_err() {
            // Failed candidates cannot establish that cached RPC bodies are
            // complete and internally consistent. Retry from the journal with
            // fresh bytes instead of retaining a malformed body indefinitely.
            self.discard_scan_cache();
        }
        result
    }
    /// Discard every provisional RPC body when any ingestion phase rejects the
    /// candidate, including validation performed after scan_events returned.
    pub(crate) fn discard_scan_cache(&mut self) {
        self.cache.clear();
        self.order.clear();
        self.cache_bytes = 0;
        self.origins.clear();
    }
    fn scan_snapshot(&mut self, cursor: Option<&str>) -> Result<Scan> {
        self.state().context("discovery phase: readiness")?;
        self.origins.clear();
        let cursor = match cursor {
            Some(c) => c.into(),
            None => {
                // A fresh database has no journal predecessor for an unstable
                // tip. Replay a bounded recent prefix to establish recovery
                // history before approaching the tip. Existing cursors are
                // never replaced or silently advanced by this bootstrap.
                let mut anchor =
                    text(&self.rpc.call("getSelectedTipHash", &json!({}))?["selectedTipHash"])?
                        .to_owned();
                let mut visited = BTreeSet::from([anchor.clone()]);
                for _ in 0..self.limits.bootstrap_depth {
                    let header = self.header(&anchor, false)?;
                    anchor = hex32(&header["previous_anchor"])?.to_owned();
                    ensure!(
                        visited.insert(anchor.clone()),
                        "cyclic selected-parent bootstrap"
                    );
                }
                self.header(&anchor, true)?;
                anchor
            }
        };
        hex32(&json!(cursor))?;
        let response = self.rpc.call(
            "getVirtualChainFromBlock",
            &json!({"startHash":cursor,"includeAcceptedTransactionIds":true}),
        )?;
        ensure!(
            serde_json::to_vec(&response)?.len() <= self.limits.max_response_bytes,
            "accepted chain response exceeds capacity"
        );
        let removed = response
            .get("removedChainBlockHashes")
            .context("removed chain proof missing")?;
        if !hashes(removed)?.is_empty() {
            return Err(self
                .reorganization(&cursor, removed, &response["addedChainBlockHashes"])?
                .into());
        }
        let added = hashes(&response["addedChainBlockHashes"])?;
        let mut groups = BTreeMap::new();
        for g in response["acceptedTransactionIds"]
            .as_array()
            .context("acceptance groups missing")?
        {
            let anchor = hex32(&g["acceptingBlockHash"])?;
            ensure!(
                groups.insert(anchor.to_owned(), g.clone()).is_none(),
                "duplicate acceptance group"
            );
        }
        ensure!(
            groups.keys().cloned().collect::<BTreeSet<_>>() == added.iter().cloned().collect(),
            "incomplete acceptance groups"
        );
        let mut out = Scan {
            cursor,
            events: vec![],
            anchors: vec![],
            details: vec![],
            more: false,
        };
        let mut total = 0;
        for anchor in added.iter().take(self.limits.max_anchors_per_scan) {
            let block = self.block(anchor)?;
            // Acceptance and ordering belong to the single authoritative RPC
            // snapshot above. Body/header identity and selected parent are
            // immutable; a later LIVE membership read would mix chain views.
            // If that snapshot is reorganized, the next scan proves its removed
            // suffix and the journal rolls back the complete committed groups.
            let header = Self::header_fields(anchor, &block, false)?;
            ensure!(
                header["previous_anchor"] == out.cursor,
                "selected acceptance parent differs"
            );
            let ids = hashes(&groups[anchor]["acceptedTransactionIds"])?;
            let wanted: BTreeSet<_> = ids.iter().cloned().collect();
            let mut found = BTreeMap::new();
            let mut found_daa = BTreeMap::new();
            let mut found_bytes = 0;
            let group_limit = self.limits.max_scan_bytes;
            let mut inspect = |b: &Value,
                               found: &mut BTreeMap<String, Value>,
                               found_bytes: &mut usize|
             -> Result<()> {
                for tx in b["transactions"]
                    .as_array()
                    .context("block transactions missing")?
                {
                    if let Some(id) = tx["verboseData"]["transactionId"].as_str()
                        && wanted.contains(id)
                        && !found.contains_key(id)
                    {
                        *found_bytes = found_bytes
                            .checked_add(serde_json::to_vec(tx)?.len())
                            .context("acceptance group byte overflow")?;
                        ensure!(
                            *found_bytes <= group_limit,
                            "acceptance group exceeds capacity"
                        );
                        found_daa.insert(id.to_owned(), b["header"]["daaScore"].clone());
                        found.insert(id.into(), tx.clone());
                    }
                }
                Ok(())
            };
            inspect(&block, &mut found, &mut found_bytes)?;
            if found.len() != ids.len() {
                let meta = &block["verboseData"];
                let mut related = Vec::new();
                if let Some(p) = meta["selectedParentHash"].as_str() {
                    related.push(p.to_owned());
                }
                for key in ["mergeSetBluesHashes", "mergeSetRedsHashes"] {
                    if let Some(a) = meta[key].as_array() {
                        for h in a {
                            related.push(hex32(h)?.to_owned());
                        }
                    }
                }
                ensure!(
                    related.len() <= self.limits.max_merge_blocks,
                    "merge set exceeds capacity"
                );
                let mut seen = BTreeSet::new();
                for h in related {
                    if h != *anchor && seen.insert(h.clone()) {
                        let b = self.block(&h)?;
                        inspect(&b, &mut found, &mut found_bytes)?;
                        if found.len() == ids.len() {
                            break;
                        }
                    }
                }
            }
            ensure!(
                found.len() == ids.len(),
                "accepted transaction body missing/pruned; cursor retained"
            );
            let stamp = uint(&header["accepted_at_ms"])?;
            let events:Vec<Value>=ids.iter().map(|id|json!({"txid":id,"transaction":found[id],"accepting_block":anchor,"accepted_at_ms":stamp,"creation_daa_score":found_daa.get(id),"acceptance_daa_score":block["header"]["daaScore"]})).collect();
            let size = serde_json::to_vec(&events)?.len();
            ensure!(
                size <= self.limits.max_scan_bytes,
                "acceptance group exceeds capacity"
            );
            if size > self.limits.max_scan_bytes - total {
                break;
            }
            out.details
                .push(json!({"anchor":anchor,"previous_anchor":out.cursor,"accepted_at_ms":stamp}));
            out.cursor = anchor.clone();
            out.anchors.push(anchor.clone());
            total += size;
            out.events.extend(events);
        }
        for e in &out.events {
            if e["transaction"]["payload"]
                .as_str()
                .is_some_and(|s| s.starts_with("4f4a4f4202"))
            {
                self.origins.insert(
                    text(&e["txid"])?.into(),
                    json!({"anchor":e["accepting_block"],"accepted_at_ms":e["accepted_at_ms"]}),
                );
            }
        }
        out.more = out.anchors.len() < added.len()
            || out.anchors.len() == self.limits.max_anchors_per_scan;
        Ok(out)
    }
    pub fn validate_job(&mut self, candidate: &Value) -> Result<Value> {
        let id = hex32(&candidate["txid"])?;
        let origin = self
            .origins
            .remove(id)
            .context("job lacks trusted acceptance origin")?;
        ensure!(
            origin["anchor"] == candidate["accepting_block"],
            "job acceptance origin differs"
        );
        let manifest =
            protocol::decode_job(&hex::decode(text(&candidate["transaction"]["payload"])?)?)?;
        // Unsupported profiles are deterministic payload errors. Once this
        // deployed profile is valid, compiler/process/provenance failures are
        // infrastructure failures and cannot authorize skipping an accepted job.
        ensure!(
            manifest["v"] == 2 && manifest["net"] == self.network,
            "unsupported deployed job profile"
        );
        ensure!(
            manifest["pledge"]
                == json!({"profile":PROFILE,"token_id":TOKEN_ID,"decimals":8,"extension":"00".repeat(32)}),
            "unsupported deployed token profile"
        );
        let programs = self
            .contracts
            .job_programs(&manifest)
            .context(RetryableJobValidation)?;
        if manifest["payment"].is_object() {
            crate::governance::genesis_head(&manifest, id, &candidate["transaction"])?;
        }
        self.utxos(&programs, id)?;
        Ok(
            json!({"job_id":id,"manifest":manifest,"discovered_txid":id,"discovered_anchor":origin["anchor"]}),
        )
    }
}
