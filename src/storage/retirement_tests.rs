use super::*;
use flate2::{Compression, write::GzEncoder};
use std::io::Write;

fn h(n: u64) -> String {
    format!("{n:064x}")
}
fn record(n: u64) -> Value {
    json!({"genesis_txid":h(n+10000),"job":{"outpoint":{"transactionId":h(n+1000),"index":2}}})
}
fn legacy(s: &Store, n: u64, corrupt: bool) -> Result<()> {
    let raw = canonical(&record(n))?;
    let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
    gzip.write_all(raw.as_bytes())?;
    let bytes = if corrupt {
        vec![1, 2, 3]
    } else {
        gzip.finish()?
    };
    s.db.execute(
        "INSERT INTO fifty_closed_archive VALUES(?,?,?,?,?,?,?)",
        params![
            h(n),
            h(n + 10000),
            h(n + 1000),
            2,
            h(999),
            bytes,
            raw.len() as i64
        ],
    )?;
    Ok(())
}

#[test]
fn legacy_migration_is_repeatable_and_preserves_corrupt_evidence_without_blocking_scan()
-> Result<()> {
    let s = Store::open(Path::new(":memory:"), None)?;
    legacy(&s, 1, true)?;
    legacy(&s, 2, false)?;
    s.apply_scan(&json!({"cursor":h(50),"scan_anchors":[h(50)]}))?;
    assert_eq!(s.get_cursor()?, Some(h(50)));
    assert!(!s.fifty_job_retired(&h(1))?);
    assert!(s.fifty_job_retired(&h(2))?);
    assert!(s.fifty_job_retired(&h(10002))?);
    assert_eq!(
        s.db.query_row("SELECT count(*) FROM fifty_closed_archive", [], |r| r
            .get::<_, i64>(0))?,
        1
    );
    assert_eq!(
        s.db.query_row(
            "SELECT count(*) FROM fifty_retirement_quarantine",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        1
    );
    s.apply_scan(&json!({"cursor":h(50),"scan_anchors":[]}))?;
    assert_eq!(
        s.db.query_row("SELECT count(*) FROM fifty_retired", [], |r| r
            .get::<_, i64>(0))?,
        1
    );
    Ok(())
}

#[test]
fn retirement_page_advances_past_sixty_four_reserved_heads() -> Result<()> {
    let s = Store::open(Path::new(":memory:"), None)?;
    for n in 1..=65 {
        s.db.execute(
            "INSERT INTO fifty_heads VALUES(?,?,'closed',?)",
            params![h(n), canonical(&record(n))?, h(999)],
        )?;
        if n <= 64 {
            s.save_wallet_transaction(
                &json!({"txid":h(n+20000),
                "inputs":[{"txid":h(n+1000),"index":2}]}),
                "prepared",
            )?;
        }
    }
    s.apply_scan(&json!({"cursor":h(50),"scan_anchors":[h(50)]}))?;
    assert!(!s.fifty_job_retired(&h(65))?);
    s.apply_scan(&json!({"cursor":h(50),"scan_anchors":[]}))?;
    assert!(s.fifty_job_retired(&h(65))?);
    assert_eq!(s.wallet_transactions(None)?.len(), 64);
    assert_eq!(s.reserved_inputs()?.len(), 64);
    assert!(s.fifty_job(&h(1))?.is_some());
    Ok(())
}
