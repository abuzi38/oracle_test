//! Dropping an in-flight async request/body future aborts it without detached workers.
use super::{FetchError, FetchResult, remaining};
use crate::http::Cancellation;
use std::{
    future::Future,
    sync::OnceLock,
    time::{Duration, Instant},
};

pub(super) fn run<F: Future>(
    future: F,
    deadline: Instant,
    cancellation: &Cancellation,
) -> FetchResult<F::Output> {
    static RUNTIME: OnceLock<Result<tokio::runtime::Runtime, String>> = OnceLock::new();
    let runtime = RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .max_blocking_threads(2)
                .enable_all()
                .build()
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(|_| FetchError("fetch_failed"))?;
    runtime.block_on(async {
        let mut future = std::pin::pin!(future);
        loop {
            if cancellation.is_cancelled() {
                return Err(FetchError("cancelled"));
            }
            let wait = remaining(deadline)?.min(Duration::from_millis(20));
            if let Ok(result) = tokio::time::timeout(wait, future.as_mut()).await {
                return Ok(result);
            }
        }
    })
}

/// RequestBuilder::send creates timeout timers eagerly. Defer that call until
/// the first poll inside our runtime, including callers on ordinary OS threads.
pub(super) fn request(
    builder: reqwest::RequestBuilder,
    deadline: Instant,
    cancellation: &Cancellation,
) -> FetchResult<reqwest::Result<reqwest::Response>> {
    run(async move { builder.send().await }, deadline, cancellation)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancellation_drops_pending_io_future_instead_of_detaching_it() {
        struct Pending(std::sync::Arc<std::sync::atomic::AtomicBool>);
        impl Future for Pending {
            type Output = ();
            fn poll(
                self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
            ) -> std::task::Poll<()> {
                std::task::Poll::Pending
            }
        }
        impl Drop for Pending {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::Release);
            }
        }
        let dropped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let token = Cancellation::default();
        let cancel = token.clone();
        let task = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            cancel.cancel();
        });
        let started = Instant::now();
        assert_eq!(
            run(
                Pending(dropped.clone()),
                started + Duration::from_secs(5),
                &token
            )
            .unwrap_err()
            .0,
            "cancelled"
        );
        task.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(dropped.load(std::sync::atomic::Ordering::Acquire));
    }
}

#[cfg(test)]
mod socket_tests {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::mpsc,
    };

    #[test]
    fn cancelling_body_read_closes_real_request_without_detached_fetch() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (closed_tx, closed_rx) = mpsc::sync_channel(1);
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                assert_eq!(stream.read(&mut byte).unwrap(), 1);
                request.push(byte[0]);
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nabc")
                .unwrap();
            stream.flush().unwrap();
            let mut byte = [0];
            closed_tx
                .send(matches!(stream.read(&mut byte), Ok(0)))
                .unwrap();
        });
        let parent = Cancellation::default();
        let child = parent.child();
        let token = child.clone();
        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let fetch = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let mut response = run(
                client.get(format!("http://{address}/")).send(),
                deadline,
                &token,
            )
            .unwrap()
            .unwrap();
            assert_eq!(
                run(response.chunk(), deadline, &token)
                    .unwrap()
                    .unwrap()
                    .unwrap()
                    .as_ref(),
                b"abc"
            );
            entered_tx.send(()).unwrap();
            run(response.chunk(), deadline, &token).unwrap_err().0
        });
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let cancelled = Instant::now();
        child.cancel();
        assert_eq!(fetch.join().unwrap(), "cancelled");
        assert!(cancelled.elapsed() < Duration::from_secs(1));
        assert!(closed_rx.recv_timeout(Duration::from_secs(2)).unwrap());
        server.join().unwrap();
        assert!(!parent.is_cancelled());
    }
}

#[cfg(test)]
#[path = "request_tests.rs"]
mod request_tests;
