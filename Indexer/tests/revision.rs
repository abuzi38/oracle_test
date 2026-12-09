use oracle_job_indexer::store::{JobUpdate, Store};
use serde_json::json;

#[test]
fn revision_tracks_effective_projection_and_rewind() {
    let mut store = Store::open_memory().unwrap();
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    let c = "c".repeat(64);
    let d = "d".repeat(64);
    store.initialize(&a).unwrap();
    assert_eq!(store.jobs_revision().unwrap(), 0);
    store.apply_anchor(&b, &[]).unwrap();
    assert_eq!(store.jobs_revision().unwrap(), 0);
    let update = JobUpdate::Upsert {
        id: "job".into(),
        value: json!({"id":"job","phase":1}),
    };
    store.apply_anchor(&c, &[update.clone()]).unwrap();
    assert_eq!(store.jobs_revision().unwrap(), 1);
    store.apply_anchor(&d, &[update]).unwrap();
    assert_eq!(store.jobs_revision().unwrap(), 1);
    store.rewind(&[d, c], &b).unwrap();
    assert_eq!(store.jobs_revision().unwrap(), 2);
}

#[test]
fn job_activation_closure_and_reorganization_restore_availability() {
    let mut store = Store::open_memory().unwrap();
    let baseline = "0".repeat(64);
    let created = "1".repeat(64);
    let activated = "2".repeat(64);
    let closed = "3".repeat(64);
    store.initialize(&baseline).unwrap();
    let row = |phase| JobUpdate::Upsert {
        id: "job".into(),
        value: json!({"id":"job","phase":phase}),
    };

    store.apply_anchor(&created, &[row(0)]).unwrap();
    assert!(store.current_jobs().unwrap().is_empty());
    store.apply_anchor(&activated, &[row(1)]).unwrap();
    assert_eq!(
        store.current_jobs().unwrap(),
        vec![json!({"id":"job","phase":1})]
    );
    store
        .apply_anchor(&closed, &[JobUpdate::Remove { id: "job".into() }])
        .unwrap();
    assert!(store.current_jobs().unwrap().is_empty());

    store.rewind(&[closed.clone()], &activated).unwrap();
    assert_eq!(
        store.current_jobs().unwrap(),
        vec![json!({"id":"job","phase":1})]
    );
    store.rewind(&[activated], &created).unwrap();
    assert!(store.current_jobs().unwrap().is_empty());
    assert_eq!(
        store.tracked_jobs().unwrap(),
        vec![json!({"id":"job","phase":0})]
    );
}

#[test]
fn outpoint_lookup_only_returns_matching_heads_at_scale() {
    use oracle_job_indexer::engine::HeadIndex;
    for count in [300, 1000] {
        let mut index = HeadIndex::default();
        for n in 0..count {
            index.insert(format!("tx{n}"), 0, format!("job{n}"));
        }
        assert_eq!(index.lookup("tx42", 0), Some("job42"));
        assert_eq!(index.lookup("foreign", 0), None);
        index.remove("tx42", 0);
        assert_eq!(index.lookup("tx42", 0), None);
    }
}

#[test]
fn benchmark_foreign_inputs_against_300_and_1000_heads() {
    use oracle_job_indexer::engine::HeadIndex;
    use std::time::Instant;
    const INPUTS: usize = 100_000;
    for count in [300, 1000] {
        let mut index = HeadIndex::default();
        for n in 0..count {
            index.insert(format!("jobtx{n}"), 0, format!("job{n}"));
        }
        let start = Instant::now();
        let mut matches = 0;
        for n in 0..INPUTS {
            matches += usize::from(index.lookup(&format!("foreign{n}"), 0).is_some());
        }
        eprintln!(
            "heads={count} foreign_inputs={INPUTS} matches={matches} elapsed_ms={}",
            start.elapsed().as_millis()
        );
        assert_eq!(matches, 0);
    }
}
