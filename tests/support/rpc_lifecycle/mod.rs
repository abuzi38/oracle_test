//! Bounded loopback gRPC peer: GetInfo/GetSink only; transaction sends are impossible.
use futures_core::Stream;
use kaspa_grpc_core::protowire::{
    GetInfoResponseMessage, GetSinkResponseMessage, KaspadRequest, KaspadResponse, RpcError,
    kaspad_request, kaspad_response,
    rpc_server::{Rpc as WireRpc, RpcServer},
};
use std::{
    net::Ipv4Addr,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::{runtime::Runtime, sync::mpsc};
use tokio_stream::wrappers::{ReceiverStream, TcpListenerStream};
use tonic::{Request, Response, Status, codec::CompressionEncoding};

type Reply = mpsc::Sender<Result<KaspadResponse, Status>>;
#[derive(Default)]
pub struct State {
    pub opened: AtomicUsize,
    pub active: AtomicUsize,
    pub requests: AtomicUsize,
    pub next_error: Mutex<Option<String>>,
    pending: Mutex<Vec<(u64, Reply)>>,
}
pub struct CountedStream {
    inner: ReceiverStream<Result<KaspadResponse, Status>>,
    state: Arc<State>,
}
impl Stream for CountedStream {
    type Item = Result<KaspadResponse, Status>;
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.get_mut().inner).poll_next(cx)
    }
}
impl Drop for CountedStream {
    fn drop(&mut self) {
        self.state.active.fetch_sub(1, Ordering::SeqCst);
    }
}
#[derive(Clone)]
struct Peer(Arc<State>);
#[tonic::async_trait]
impl WireRpc for Peer {
    type MessageStreamStream = CountedStream;
    async fn message_stream(
        &self,
        request: Request<tonic::Streaming<KaspadRequest>>,
    ) -> Result<Response<Self::MessageStreamStream>, Status> {
        // Even a broken implementation cannot open unbounded fixture sessions.
        self.0
            .opened
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < 24).then_some(n + 1)
            })
            .map_err(|_| Status::resource_exhausted("fixture session cap"))?;
        self.0.active.fetch_add(1, Ordering::SeqCst);
        let state = self.0.clone();
        let mut incoming = request.into_inner();
        let (sender, receiver) = mpsc::channel(16);
        tokio::spawn(async move {
            while let Ok(Some(message)) = incoming.message().await {
                state.requests.fetch_add(1, Ordering::SeqCst);
                let payload = match message.payload {
                    Some(kaspad_request::Payload::GetInfoRequest(_)) => {
                        let failure = state.next_error.lock().unwrap().take();
                        if failure.as_deref() == Some("fixture: close transport") {
                            let _ = sender
                                .send(Err(Status::unavailable("fixture transport loss")))
                                .await;
                            break;
                        }
                        let error = failure.map(|message| RpcError { message });
                        kaspad_response::Payload::GetInfoResponse(GetInfoResponseMessage {
                            p2p_id: "loopback-fixture".into(),
                            mempool_size: 0,
                            server_version: "loopback-fixture".into(),
                            is_utxo_indexed: true,
                            is_synced: true,
                            has_notify_command: true,
                            has_message_id: true,
                            error,
                        })
                    }
                    Some(kaspad_request::Payload::GetSinkRequest(_)) => {
                        state
                            .pending
                            .lock()
                            .unwrap()
                            .push((message.id, sender.clone()));
                        continue;
                    }
                    _ => {
                        let _ = sender
                            .send(Err(Status::unimplemented("GetInfo/GetSink fixture")))
                            .await;
                        break;
                    }
                };
                if sender
                    .send(Ok(KaspadResponse {
                        id: message.id,
                        payload: Some(payload),
                    }))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        Ok(Response::new(CountedStream {
            inner: ReceiverStream::new(receiver),
            state: self.0.clone(),
        }))
    }
}
pub struct Server {
    runtime: Runtime,
    pub address: String,
    pub state: Arc<State>,
}
impl Server {
    pub fn start() -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let state = Arc::new(State::default());
        let address = runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .unwrap();
            let address = listener.local_addr().unwrap();
            assert_eq!(address.ip(), Ipv4Addr::LOCALHOST);
            assert_ne!(address.port(), 16110);
            let service = RpcServer::new(Peer(state.clone()))
                .accept_compressed(CompressionEncoding::Gzip)
                .send_compressed(CompressionEncoding::Gzip);
            tokio::spawn(async move {
                tonic::transport::Server::builder()
                    .add_service(service)
                    .serve_with_incoming(TcpListenerStream::new(listener))
                    .await
                    .unwrap();
            });
            address.to_string()
        });
        Self {
            runtime,
            address,
            state,
        }
    }
    pub fn error_once(&self, message: &str) {
        *self.state.next_error.lock().unwrap() = Some(message.into());
    }
    pub fn wait(&self, predicate: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !predicate() {
            assert!(
                Instant::now() < deadline,
                "fixture condition did not become true"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    pub fn wait_pending(&self, count: usize) {
        self.wait(|| self.state.pending.lock().unwrap().len() == count);
    }
    pub fn respond_sink(&self) {
        let (id, sender) = self.state.pending.lock().unwrap().remove(0);
        self.runtime.block_on(async {
            sender
                .send(Ok(KaspadResponse {
                    id,
                    payload: Some(kaspad_response::Payload::GetSinkResponse(
                        GetSinkResponseMessage {
                            sink: "11".repeat(32),
                            error: None,
                        },
                    )),
                }))
                .await
                .unwrap();
        });
    }
    pub fn assert_sessions(&self, opened: usize, active: usize) {
        self.wait(|| self.state.active.load(Ordering::SeqCst) == active);
        assert_eq!(self.state.opened.load(Ordering::SeqCst), opened);
    }
}
