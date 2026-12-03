//! Real request timers must be constructed inside Tokio, even from OS threads.
use super::*;
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::mpsc,
    thread::{self, JoinHandle},
};

fn accept(listener: &TcpListener) -> TcpStream {
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                return stream;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "local request never connected");
                thread::sleep(Duration::from_millis(2));
            }
            Err(error) => panic!("local accept failed: {error}"),
        }
    }
}
fn read_headers(stream: &mut TcpStream) {
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        assert_eq!(stream.read(&mut byte).unwrap(), 1);
        request.push(byte[0]);
        assert!(request.len() < 16384, "unexpected local request size");
    }
}
fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(2))
        .build()
        .unwrap()
}
struct WaitingServer {
    address: SocketAddr,
    entered: mpsc::Receiver<()>,
    closed: mpsc::Receiver<bool>,
    handle: JoinHandle<()>,
}
fn waiting_server() -> WaitingServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let (entered_tx, entered) = mpsc::sync_channel(1);
    let (closed_tx, closed) = mpsc::sync_channel(1);
    let handle = thread::spawn(move || {
        let mut stream = accept(&listener);
        read_headers(&mut stream);
        entered_tx.send(()).unwrap();
        let mut byte = [0];
        closed_tx
            .send(matches!(stream.read(&mut byte), Ok(0)))
            .unwrap();
    });
    WaitingServer {
        address,
        entered,
        closed,
        handle,
    }
}

#[test]
fn timed_request_from_plain_os_thread_receives_response() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let mut stream = accept(&listener);
        read_headers(&mut stream);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n42")
            .unwrap();
        stream.flush().unwrap();
    });
    let received = thread::spawn(move || {
        assert!(tokio::runtime::Handle::try_current().is_err());
        let deadline = Instant::now() + Duration::from_secs(3);
        let builder = client()
            .get(format!("http://{address}/"))
            .timeout(Duration::from_secs(2));
        let token = Cancellation::default();
        let response = request(builder, deadline, &token).unwrap().unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        run(response.bytes(), deadline, &token).unwrap().unwrap()
    })
    .join()
    .unwrap();
    assert_eq!(received.as_ref(), b"42");
    server.join().unwrap();
}

#[test]
fn cancelling_timed_request_closes_socket_with_cached_client_still_alive() {
    let server = waiting_server();
    let client = client();
    let retained_client = client.clone();
    let parent = Cancellation::default();
    let token = parent.child();
    let worker_token = token.clone();
    let address = server.address;
    let fetch = thread::spawn(move || {
        assert!(tokio::runtime::Handle::try_current().is_err());
        request(
            client
                .get(format!("http://{address}/"))
                .timeout(Duration::from_secs(5)),
            Instant::now() + Duration::from_secs(6),
            &worker_token,
        )
        .unwrap_err()
        .0
    });
    server.entered.recv_timeout(Duration::from_secs(2)).unwrap();
    let cancelled = Instant::now();
    token.cancel();
    assert_eq!(fetch.join().unwrap(), "cancelled");
    assert!(cancelled.elapsed() < Duration::from_secs(1));
    assert!(server.closed.recv_timeout(Duration::from_secs(2)).unwrap());
    assert!(!parent.is_cancelled());
    server.handle.join().unwrap();
    drop(retained_client);
}

#[test]
fn reqwest_request_timeout_from_plain_os_thread_closes_socket() {
    let server = waiting_server();
    let client = client();
    let retained_client = client.clone();
    let address = server.address;
    let started = Instant::now();
    let fetch = thread::spawn(move || {
        assert!(tokio::runtime::Handle::try_current().is_err());
        request(
            client
                .get(format!("http://{address}/"))
                .timeout(Duration::from_millis(250)),
            Instant::now() + Duration::from_secs(3),
            &Cancellation::default(),
        )
        .unwrap()
        .unwrap_err()
        .is_timeout()
    });
    server.entered.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(
        fetch.join().unwrap(),
        "the configured reqwest timer must fire"
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(server.closed.recv_timeout(Duration::from_secs(2)).unwrap());
    server.handle.join().unwrap();
    drop(retained_client);
}
