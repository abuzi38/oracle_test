use super::*;

fn status(activity: &str, cursor: u64) -> Value {
    json!({"counts":{"fifty_jobs":0},"discovered":0,
        "discovery_error":false,"discovery_failure":null,
        "cursor":cursor,"scan_activity":activity,"fifty_worker_idle":true})
}

#[test]
fn tip_changes_and_reorgs_are_summarized_without_per_tick_output() {
    let start = Instant::now();
    let mut logger = StatusLog::default();
    assert!(logger.record(&status("advance", 1), start).is_some());
    for i in 1..60 {
        let activity = if i % 2 == 0 {
            "reorganization"
        } else {
            "unchanged"
        };
        assert!(
            logger
                .record(&status(activity, i), start + Duration::from_secs(i))
                .is_none()
        );
    }
    let summary = logger
        .record(&status("view_changed", 60), start + HEARTBEAT)
        .unwrap();
    assert_eq!(summary["scan_metrics"]["scans"], 60);
    assert_eq!(summary["scan_metrics"]["unchanged"], 30);
    assert_eq!(summary["scan_metrics"]["reorganizations"], 29);
    assert_eq!(summary["scan_metrics"]["view_changes"], 1);
    assert!(!serde_json::to_string(&summary).unwrap().contains('\n'));
}

#[test]
fn errors_changes_and_recovery_are_reported_immediately() {
    let start = Instant::now();
    let mut logger = StatusLog::default();
    let initial = status("unchanged", 1);
    logger.record(&initial, start);
    let mut failed = initial.clone();
    failed["discovery_error"] = json!(true);
    failed["discovery_failure"] = json!({"phase":"accepted_chain"});
    assert!(logger.record(&failed, start).is_some());
    assert!(logger.record(&failed, start).is_some());
    assert!(logger.record(&initial, start).is_some());
    let mut changed = initial;
    changed["counts"]["fifty_jobs"] = json!(1);
    assert!(logger.record(&changed, start).is_some());
}

#[test]
fn discovered_work_is_reported_even_when_total_counts_match() {
    let start = Instant::now();
    let mut logger = StatusLog::default();
    let mut value = status("unchanged", 1);
    logger.record(&value, start);
    value["discovered"] = json!(1);
    assert!(logger.record(&value, start).is_some());
    value["discovered"] = json!(0);
    assert!(logger.record(&value, start).is_none());
}
