
        CREATE TABLE IF NOT EXISTS jobs (
            job_id TEXT PRIMARY KEY,
            manifest TEXT NOT NULL,
            discovered_txid TEXT NOT NULL,
            discovered_anchor TEXT,
            round_snapshots TEXT NOT NULL DEFAULT '{}',
            snapshot_cursor TEXT,
            snapshot_progress INTEGER NOT NULL DEFAULT -1
        );
        CREATE TABLE IF NOT EXISTS metadata (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS wallet_transactions (
            txid TEXT PRIMARY KEY, payload TEXT NOT NULL,
            status TEXT NOT NULL CHECK(status IN ('prepared','submitted','confirmed','expired'))
        );
        CREATE TABLE IF NOT EXISTS wallet_cells (
            txid TEXT NOT NULL, output_index INTEGER NOT NULL,
            cell TEXT NOT NULL, PRIMARY KEY(txid, output_index)
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS wallet_recovery_cells (
            txid TEXT NOT NULL, output_index INTEGER NOT NULL,
            cell TEXT NOT NULL, anchor TEXT NOT NULL,
            PRIMARY KEY(txid, output_index)
        ) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS scan_history (
            anchor TEXT PRIMARY KEY,
            previous_anchor TEXT,
            epoch INTEGER NOT NULL CHECK(epoch >= 0),
            affected INTEGER NOT NULL CHECK(affected IN (0,1))
        );
        CREATE TABLE IF NOT EXISTS reports (
            job_id TEXT NOT NULL REFERENCES jobs(job_id),
            round_index INTEGER NOT NULL CHECK(round_index >= 0),
            payload TEXT NOT NULL,
            status TEXT NOT NULL CHECK(status IN
                ('prepared', 'retry', 'submitted', 'confirmed', 'expired')),
            txid TEXT,
            attempts INTEGER NOT NULL DEFAULT 0,
            last_error TEXT,
            PRIMARY KEY(job_id, round_index)
        );
    
        -- Accepted batches reconcile by txid; pending work filters by status.
        CREATE INDEX IF NOT EXISTS reports_txid ON reports(txid);
        CREATE INDEX IF NOT EXISTS reports_status ON reports(status);
        CREATE INDEX IF NOT EXISTS wallet_transactions_status ON wallet_transactions(status);
        CREATE INDEX IF NOT EXISTS wallet_recovery_anchor ON wallet_recovery_cells(anchor);

CREATE TABLE IF NOT EXISTS reward_heads (
 payment_id TEXT PRIMARY KEY, head TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS reward_events (
 payment_id TEXT NOT NULL, txid TEXT NOT NULL, anchor TEXT NOT NULL,
 update_json TEXT NOT NULL, UNIQUE(payment_id,txid)
);
CREATE INDEX IF NOT EXISTS reward_event_anchor ON reward_events(anchor);
CREATE TABLE IF NOT EXISTS reward_claims (
 payment_id TEXT NOT NULL, node_key TEXT NOT NULL, answer TEXT NOT NULL,
 status TEXT NOT NULL CHECK(status IN ('pending','frozen','paid')),
 txid TEXT, PRIMARY KEY(payment_id,node_key)
);
CREATE TABLE IF NOT EXISTS reward_attempts (
 txid TEXT PRIMARY KEY, payment_id TEXT NOT NULL, node_key TEXT NOT NULL,
 payload TEXT NOT NULL, invalidated_by TEXT, invalidated_anchor TEXT
);
CREATE INDEX IF NOT EXISTS reward_attempt_payment ON reward_attempts(payment_id);
CREATE TABLE IF NOT EXISTS reward_spends (
 input_txid TEXT NOT NULL, input_index INTEGER NOT NULL,
 spending_txid TEXT NOT NULL, anchor TEXT NOT NULL,
 PRIMARY KEY(input_txid,input_index)
);

-- Collected observations survive fee/RPC failures before any signing occurs.
CREATE TABLE IF NOT EXISTS collected_rounds (
 job_id TEXT NOT NULL REFERENCES jobs(job_id) ON DELETE CASCADE,
 round_index INTEGER NOT NULL CHECK(round_index >= 0),
 record TEXT NOT NULL, observation TEXT NOT NULL, deadline INTEGER NOT NULL,
 PRIMARY KEY(job_id,round_index)
);

-- Operator sends are one-shot. Delivery evidence never changes signed payloads.
CREATE TABLE IF NOT EXISTS wallet_deliveries (
 txid TEXT PRIMARY KEY REFERENCES wallet_transactions(txid) ON DELETE CASCADE,
 status TEXT NOT NULL CHECK(status IN ('prepared','sending','accepted','unknown','rejected','replaced','confirmed')),
 reason TEXT, replacement_txid TEXT
);

CREATE TABLE IF NOT EXISTS fifty_heads(job_id TEXT PRIMARY KEY,record TEXT NOT NULL,status TEXT NOT NULL,anchor TEXT);
CREATE TABLE IF NOT EXISTS fifty_events(sequence INTEGER PRIMARY KEY AUTOINCREMENT,job_id TEXT NOT NULL,anchor TEXT NOT NULL,record TEXT NOT NULL,status TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS fifty_events_job ON fifty_events(job_id,sequence);
CREATE TABLE IF NOT EXISTS fifty_observations(job_id TEXT NOT NULL,node_key TEXT NOT NULL,observation TEXT NOT NULL,PRIMARY KEY(job_id,node_key));
CREATE TABLE IF NOT EXISTS fifty_admissions(job_id TEXT NOT NULL,node_key TEXT NOT NULL,txid TEXT NOT NULL UNIQUE,PRIMARY KEY(job_id,node_key,txid));
CREATE TABLE IF NOT EXISTS fifty_receipts(job_id TEXT NOT NULL,node_key TEXT NOT NULL,txid TEXT NOT NULL UNIQUE,PRIMARY KEY(job_id,node_key,txid));
CREATE TABLE IF NOT EXISTS fifty_cells(txid TEXT NOT NULL,output_index INTEGER NOT NULL,cell TEXT NOT NULL,anchor TEXT NOT NULL,spent_anchor TEXT,PRIMARY KEY(txid,output_index));
CREATE TABLE IF NOT EXISTS fifty_conflicts(txid TEXT NOT NULL,anchor TEXT NOT NULL,PRIMARY KEY(txid,anchor));
CREATE TABLE IF NOT EXISTS fifty_variants(txid TEXT PRIMARY KEY,family_id TEXT NOT NULL,payload TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS fifty_variant_family ON fifty_variants(family_id);

-- Finalized public results, compressed after the complete reorg window expires.
CREATE TABLE IF NOT EXISTS fifty_closed_archive(
 job_id TEXT PRIMARY KEY,genesis_txid TEXT,head_txid TEXT NOT NULL,head_index INTEGER NOT NULL,
 anchor TEXT NOT NULL,record BLOB NOT NULL,decoded_bytes INTEGER NOT NULL CHECK(decoded_bytes>=0)
);
CREATE INDEX IF NOT EXISTS fifty_archive_genesis ON fifty_closed_archive(genesis_txid);
CREATE UNIQUE INDEX IF NOT EXISTS fifty_archive_head ON fifty_closed_archive(head_txid,head_index);
-- Terminal public results are forgotten; compact markers prevent rediscovery.
CREATE TABLE IF NOT EXISTS fifty_retired(
 job_id TEXT PRIMARY KEY,genesis_txid TEXT,head_txid TEXT NOT NULL,head_index INTEGER NOT NULL,anchor TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS fifty_retired_genesis ON fifty_retired(genesis_txid);
CREATE TABLE IF NOT EXISTS fifty_retirement_quarantine(job_id TEXT PRIMARY KEY,reason TEXT NOT NULL);
-- Only locally owned, still redeemable anchors retain minimal signing evidence.
CREATE TABLE IF NOT EXISTS fifty_refund_proofs(
 job_id TEXT PRIMARY KEY,genesis_txid TEXT,head_txid TEXT NOT NULL,head_index INTEGER NOT NULL,
 anchor TEXT NOT NULL,proof TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS fifty_refund_head ON fifty_refund_proofs(head_txid,head_index);
CREATE INDEX IF NOT EXISTS fifty_refund_genesis ON fifty_refund_proofs(genesis_txid);
CREATE TABLE IF NOT EXISTS fifty_refund_events(
 sequence INTEGER PRIMARY KEY AUTOINCREMENT,job_id TEXT NOT NULL,anchor TEXT NOT NULL,proof TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS fifty_refund_event_job ON fifty_refund_events(job_id,sequence);
CREATE INDEX IF NOT EXISTS fifty_events_anchor ON fifty_events(anchor);

-- Indexed public head lookups and bounded keyset scheduling.
CREATE INDEX IF NOT EXISTS fifty_heads_outpoint ON fifty_heads(
 json_extract(record,'$.job.outpoint.transactionId'), json_extract(record,'$.job.outpoint.index'));
CREATE INDEX IF NOT EXISTS fifty_heads_genesis ON fifty_heads(json_extract(record,'$.genesis_txid'));
CREATE INDEX IF NOT EXISTS fifty_ready_jobs ON fifty_heads(
 status,json_extract(record,'$.manifest.profile'),job_id,json_extract(record,'$.manifest.query_at'));
CREATE INDEX IF NOT EXISTS fifty_next_query ON fifty_heads(
 status,json_extract(record,'$.manifest.profile'),json_extract(record,'$.manifest.query_at'));

-- A compact terminal source decision is local, independent of chain rewinds.
CREATE TABLE IF NOT EXISTS fifty_job_rejections(
 job_id TEXT PRIMARY KEY,node_key TEXT NOT NULL,reason TEXT NOT NULL
) WITHOUT ROWID;
