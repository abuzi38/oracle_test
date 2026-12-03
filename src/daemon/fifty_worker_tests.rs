use super::*;

#[test]
fn pulse_during_processing_is_queued_and_survives_finish() {
    let (sender, receiver) = mpsc::sync_channel(1);
    let wake = Wake::new(sender);
    wake.pulse();
    receiver.recv().unwrap();
    wake.begin();
    assert!(!wake.idle());
    let concurrent = wake.clone();
    thread::spawn(move || {
        for _ in 0..10_000 {
            concurrent.pulse();
        }
    })
    .join()
    .unwrap();
    wake.finish();
    assert!(!wake.idle(), "finishing work erased the next wake");
    receiver.try_recv().expect("new work was not queued");
    assert!(matches!(
        receiver.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    wake.begin();
    wake.finish();
    assert!(wake.idle());
}

#[test]
fn completion_wake_interrupts_idle_wait_and_full_queue_stays_nonblocking() {
    let (sender, receiver) = mpsc::sync_channel(1);
    let wake = Wake::new(sender);
    let waiter = thread::spawn(move || receiver.recv_timeout(Duration::from_secs(1)));
    wake.pulse();
    assert!(waiter.join().unwrap().is_ok());

    let (sender, receiver) = mpsc::sync_channel(1);
    sender.try_send(()).unwrap();
    let wake = Wake::new(sender);
    wake.pulse(); // A full bounded queue already represents the requested work.
    assert!(!wake.idle());
    receiver.recv().unwrap();
    wake.begin();
    wake.finish();
    assert!(wake.idle());
}

#[test]
fn worker_idle_accounts_for_processing_and_uncommitted_collection() {
    let (sender, _receiver) = mpsc::sync_channel(1);
    let worker = FiftyWorker {
        wake: Wake::new(sender),
        collecting: Arc::new(AtomicBool::new(false)),
        chain_healthy: Arc::new(AtomicBool::new(true)),
        cancellation: Cancellation::default(),
        handle: None,
    };
    assert!(worker.idle());
    worker.wake.begin();
    assert!(!worker.idle());
    worker.wake.finish();
    worker.collecting.store(true, Ordering::Release);
    assert!(!worker.idle());
    worker.collecting.store(false, Ordering::Release);
    assert!(worker.idle());
}
