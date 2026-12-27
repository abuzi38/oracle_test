use super::*;
fn fixture() -> (Candidate, SelectedConflict) {
    let candidate = Candidate {
        key: JobKey {
            id: "job".into(),
            head: "next:2".into(),
            generation: 3,
        },
        previous: "prior".into(),
        spent: "old:2".into(),
        frozen: FrozenObservation {
            job_id: "job".into(),
            node_key: "key".into(),
            manifest_hash: "hash".into(),
            query_at: 1,
            collected_at: 2,
            selected_source_index: 0,
            selected_value: "1".into(),
        },
        started: Instant::now(),
        proven: false,
    };
    (
        candidate,
        SelectedConflict {
            spender_txid: "next".into(),
            spent_outpoint: "old:2".into(),
            accepting_block: "block".into(),
            acceptance_blue_score: 99,
            checked_blue_score: 110,
        },
    )
}

#[test]
fn no_reuse_without_exact_proof_and_fresh_identity() {
    let (mut slot, mut proof) = fixture();
    let mut key = slot.key.clone();
    let mut frozen = slot.frozen.clone();
    assert!(!slot.matches(&key, &frozen, Instant::now()));
    slot.observe("other", &proof);
    assert!(!slot.proven);
    proof.checked_blue_score = 109;
    slot.observe("prior", &proof);
    assert!(!slot.proven);
    proof.checked_blue_score = 110;
    proof.spent_outpoint = "fee:0".into();
    slot.observe("prior", &proof);
    assert!(!slot.proven);
    proof.spent_outpoint = "old:2".into();
    proof.spender_txid = "other".into();
    slot.observe("prior", &proof);
    assert!(!slot.proven);
    proof.spender_txid = "next".into();
    slot.observe("prior", &proof);
    assert!(slot.matches(&key, &frozen, Instant::now()));
    key.generation += 1;
    assert!(!slot.matches(&key, &frozen, Instant::now()));
    key.generation -= 1;
    key.head = "later:2".into();
    assert!(!slot.matches(&key, &frozen, Instant::now()));
    key = slot.key.clone();
    assert!(!slot.matches(&key, &frozen, slot.started + Duration::from_secs(6)));
    frozen.selected_value = "9".into();
    assert!(!slot.matches(&key, &frozen, Instant::now()));
}
#[test]
fn only_single_foreign_admission_is_eligible() {
    let mut entry = PendingDetail {
        txid: "prior".into(),
        operation: "admit".into(),
        head_outpoint: "old:2".into(),
        status: "send_started".into(),
        selected_conflict_observed: false,
    };
    assert!(predecessor(&[entry.clone()], "next:2").is_some());
    for bad in ["old:2", "prior:2", "next:1", "broken"] {
        assert!(predecessor(&[entry.clone()], bad).is_none());
    }
    assert!(predecessor(&[entry.clone(), entry.clone()], "next:2").is_none());
    entry.operation = "receipt".into();
    assert!(predecessor(&[entry.clone()], "next:2").is_none());
    entry.operation = "admit".into();
    entry.status = "prepared".into();
    assert!(predecessor(&[entry.clone()], "next:2").is_none());
    entry.status = "send_started".into();
    entry.selected_conflict_observed = true;
    assert!(predecessor(&[entry], "next:2").is_none());
}

fn mock_admit(action: Action) -> PreparedWork {
    PreparedWork {
        action,
        job_id: "job".into(),
        head_outpoint: "next:2".into(),
        txid: "draft".into(),
        admission_previous_pool_sompi: Some(50),
        intent: json!({}),
        preview: json!({}),
        inputs: vec![],
    }
}

#[test]
fn preview_requires_proof_and_is_single_use() {
    for (action, prove, discard, expected) in [
        (Action::Admit, false, false, false),
        (Action::Receipt, true, false, false),
        (Action::Activate, true, false, false),
        (Action::Admit, true, true, false),
        (Action::Admit, true, false, true),
    ] {
        let (candidate, proof) = fixture();
        let key = candidate.key.clone();
        let frozen = candidate.frozen.clone();
        let mut p = Preview::new();
        p.candidate = Some(candidate);
        assert!(p.lane.start("job".into(), move || Some(mock_admit(action))));
        let deadline = Instant::now() + Duration::from_secs(2);
        while !p.lane.has_capacity() {
            assert!(Instant::now() < deadline);
            p.poll();
            std::thread::yield_now();
        }
        if prove {
            p.observe("prior", &proof);
        }
        if discard {
            p.discard("prior");
        }
        assert_eq!(p.take(&key, &frozen).is_some(), expected);
        assert!(p.take(&key, &frozen).is_none());
    }
}

#[test]
fn late_preview_never_delays_dispatch_or_crosses_a_reorg() {
    for reorg in [false, true] {
        let (candidate, proof) = fixture();
        let key = candidate.key.clone();
        let frozen = candidate.frozen.clone();
        let mut p = Preview::new();
        p.candidate = Some(candidate);
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(p.lane.start("job".into(), move || {
            rx.recv_timeout(Duration::from_secs(2)).unwrap();
            Some(mock_admit(Action::Admit))
        }));
        p.observe("prior", &proof);
        if reorg {
            p.clear();
        }
        assert!(p.take(&key, &frozen).is_none());
        tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !p.lane.has_capacity() {
            assert!(Instant::now() < deadline);
            p.poll();
            std::thread::yield_now();
        }
        assert!(p.take(&key, &frozen).is_none());
        assert!(p.ready.is_none());
    }
}
