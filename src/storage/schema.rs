use anyhow::Result;
use rusqlite::Connection;
pub(super) fn initialize(db: &Connection) -> Result<()> {
    db.execute_batch(include_str!("schema.sql"))?;
    db.execute_batch("BEGIN IMMEDIATE; INSERT OR IGNORE INTO metadata VALUES ('reorg_epoch','0'); INSERT OR IGNORE INTO metadata SELECT 'reorg_baseline_ready',CASE WHEN EXISTS(SELECT 1 FROM metadata WHERE key='cursor') THEN '0' ELSE '1' END;")?;
    for table in [
        "fifty_closed_archive",
        "fifty_retired",
        "fifty_retirement_quarantine",
        "fifty_refund_proofs",
        "fifty_refund_events",
        "fifty_job_rejections",
        "fifty_variants",
        "fifty_conflicts",
        "fifty_cells",
        "fifty_receipts",
        "fifty_heads",
        "fifty_events",
        "fifty_observations",
        "fifty_admissions",
        "jobs",
        "reports",
        "wallet_cells",
        "wallet_transactions",
        "wallet_deliveries",
        "metadata",
        "reward_heads",
        "reward_events",
        "reward_claims",
        "reward_attempts",
        "reward_spends",
    ] {
        for operation in ["INSERT", "UPDATE", "DELETE"] {
            let condition = if table == "metadata" {
                match operation {
                    "INSERT" => " WHEN NEW.key NOT IN ('cursor','reorg_epoch')",
                    "DELETE" => " WHEN OLD.key NOT IN ('cursor','reorg_epoch')",
                    _ => {
                        " WHEN NEW.key NOT IN ('cursor','reorg_epoch') OR OLD.key NOT IN ('cursor','reorg_epoch')"
                    }
                }
            } else {
                ""
            };
            db.execute_batch(&format!(concat!(
"CREATE TRIGGER IF NOT EXISTS reorg_{table}_{} AFTER {operation} ON {table}{condition} BEGIN UPDATE metadata ",
"SET value=CAST(value AS INTEGER)+1 WHERE key='reorg_epoch'; END;"
), operation.to_lowercase(), table = table, operation = operation, condition = condition))?;
        }
    }
    db.execute_batch("COMMIT")?;
    Ok(())
}
