use super::enabled::ConnectTimings;
use super::*;
use crate::http::{
    HttpBody, RequestOptions, collect_body, post_json_bytes, send, send_stream,
    send_with_small_body_limit,
};
use axum::Router;
use axum::body::Body;
use axum::extract::Path;
use axum::response::Response as AxumResponse;
use axum::routing::{get, post, put};
use bytes::Bytes;
use http::{Method, StatusCode, Uri, Version, header};
use http_body_util::{BodyExt, Full, combinators::BoxBody};
use hyper_util::client::legacy::connect::{Connection, HttpConnector, HttpInfo};
use std::convert::Infallible;
use std::io::Write;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use tower_service::Service;

// The observer slot is process-wide; tests that install one take turns.
static OBSERVER_LOCK: Mutex<()> = Mutex::new(());

const LARGE_LEN: usize = 600 * 1024;

fn large_payload() -> Vec<u8> {
    (0..LARGE_LEN).map(|i| (i % 251) as u8).collect()
}

fn gzip_payload() -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder
        .write_all(br#"{"gzipped":true,"padding":"aaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#)
        .unwrap();
    encoder.finish().unwrap()
}

const SSE_TEXT: &str = "id: 1\ndata: hello\n\nid: 2\ndata: world\n\n";

async fn spawn_server() -> SocketAddr {
    async fn large() -> AxumResponse {
        let payload = large_payload();
        let chunks: Vec<Result<Bytes, Infallible>> = payload
            .chunks(8 * 1024)
            .map(|c| Ok(Bytes::copy_from_slice(c)))
            .collect();
        AxumResponse::builder()
            .body(Body::from_stream(futures::stream::iter(chunks)))
            .unwrap()
    }

    async fn gzip() -> AxumResponse {
        AxumResponse::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CONTENT_ENCODING, "gzip")
            .body(Body::from(gzip_payload()))
            .unwrap()
    }

    async fn slow(Path(n): Path<usize>) -> AxumResponse {
        let stream = futures::StreamExt::then(futures::stream::iter(0..n), |i| async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            Ok::<_, Infallible>(Bytes::from(format!("tick-{i};")))
        });
        AxumResponse::builder()
            .body(Body::from_stream(stream))
            .unwrap()
    }

    async fn redirect(Path(n): Path<u32>) -> AxumResponse {
        let location = if n == 0 {
            "/small".to_string()
        } else {
            format!("/redirect/{}", n - 1)
        };
        AxumResponse::builder()
            .status(302)
            .header(header::LOCATION, location)
            .body(Body::empty())
            .unwrap()
    }

    async fn sse() -> AxumResponse {
        let chunks = vec![
            Ok::<_, Infallible>("id: 1\ndata: hello\n\n"),
            Ok("id: 2\ndata: world\n\n"),
        ];
        AxumResponse::builder()
            .header(header::CONTENT_TYPE, "text/event-stream")
            .body(Body::from_stream(futures::stream::iter(chunks)))
            .unwrap()
    }

    let app = Router::new()
        .route("/small", get(|| async { "hello" }))
        .route("/large", get(large))
        .route("/gzip", get(gzip))
        .route("/slow/{n}", get(slow))
        .route("/redirect/{n}", get(redirect))
        .route("/sse", get(sse))
        .route("/echo", post(|body: Bytes| async move { body }))
        .route(
            "/upload",
            put(|body: Bytes| async move { format!("{}", body.len()) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

#[derive(Default)]
struct Recording {
    events: Mutex<Vec<NetworkEvent>>,
}

impl NetworkObserver for Recording {
    fn on_event(&self, event: NetworkEvent) {
        self.events.lock().unwrap().push(event);
    }
}

#[derive(Debug, Default)]
struct Trace {
    start: Option<NetworkRequestStart>,
    head: Option<NetworkResponseHead>,
    request_body: Vec<u8>,
    body: Vec<u8>,
    chunks: usize,
    request_chunk_times: Vec<Instant>,
    response_chunk_times: Vec<Instant>,
    end: Option<NetworkRequestEnd>,
    /// Event kinds in arrival order, for ordering assertions.
    order: Vec<&'static str>,
}

/// Events seen so far must be a prefix of: start, request chunks, head,
/// response chunks, end.
fn check_order(t: &Trace) {
    let rank = |kind: &str| match kind {
        "start" => 0,
        "request_chunk" => 1,
        "head" => 2,
        "chunk" => 3,
        "end" => 4,
        _ => unreachable!(),
    };
    assert_eq!(
        t.order.first(),
        Some(&"start"),
        "start must come first: {t:#?}"
    );
    assert_eq!(
        t.order.iter().filter(|k| **k == "start").count(),
        1,
        "{t:#?}"
    );
    assert!(
        t.order.iter().filter(|k| **k == "head").count() <= 1,
        "{t:#?}"
    );
    assert!(
        t.order.windows(2).all(|w| rank(w[0]) <= rank(w[1])),
        "events out of order: {:?}",
        t.order
    );
    if t.end.is_some() {
        assert_eq!(t.order.last(), Some(&"end"), "end must come last: {t:#?}");
    }
    check_chunk_times(t);
}

/// Chunk stamps rise per direction and fall within start..end.
fn check_chunk_times(t: &Trace) {
    let Some(start) = &t.start else { return };
    let end = t.end.as_ref().map(|e| start.started_at + e.duration);
    for times in [&t.request_chunk_times, &t.response_chunk_times] {
        assert!(times.windows(2).all(|w| w[0] <= w[1]), "{t:#?}");
        for at in times {
            assert!(*at >= start.started_at, "chunk before start: {t:#?}");
            if let Some(end) = end {
                assert!(*at <= end, "chunk after end: {t:#?}");
            }
        }
    }
}

impl Recording {
    fn traces(&self) -> Vec<Trace> {
        let events = self.events.lock().unwrap();
        let mut traces: Vec<(NetworkRequestId, Trace)> = Vec::new();
        fn slot(traces: &mut Vec<(NetworkRequestId, Trace)>, id: NetworkRequestId) -> &mut Trace {
            if let Some(pos) = traces.iter().position(|(i, _)| *i == id) {
                &mut traces[pos].1
            } else {
                traces.push((id, Trace::default()));
                &mut traces.last_mut().unwrap().1
            }
        }
        for event in events.iter() {
            match event {
                NetworkEvent::RequestStart(e) => {
                    let t = slot(&mut traces, e.id);
                    t.start = Some(e.clone());
                    t.order.push("start");
                }
                NetworkEvent::RequestBodyChunk(c) => {
                    let t = slot(&mut traces, c.id);
                    t.request_body.extend_from_slice(&c.chunk);
                    t.request_chunk_times.push(c.at);
                    t.order.push("request_chunk");
                }
                NetworkEvent::ResponseHead(e) => {
                    let t = slot(&mut traces, e.id);
                    t.head = Some(e.clone());
                    t.order.push("head");
                }
                NetworkEvent::ResponseBodyChunk(c) => {
                    let t = slot(&mut traces, c.id);
                    t.body.extend_from_slice(&c.chunk);
                    t.response_chunk_times.push(c.at);
                    t.chunks += 1;
                    t.order.push("chunk");
                }
                NetworkEvent::RequestEnd(e) => {
                    let t = slot(&mut traces, e.id);
                    assert!(t.end.is_none(), "second RequestEnd: {:#?}", t);
                    t.end = Some(e.clone());
                    t.order.push("end");
                }
            }
        }
        let traces: Vec<_> = traces.into_iter().map(|(_, t)| t).collect();
        traces.iter().for_each(check_order);
        traces
    }

    /// Traces whose request path starts with `path`, in start order.
    fn for_path(&self, path: &str) -> Vec<Trace> {
        self.traces()
            .into_iter()
            .filter(|t| {
                t.start
                    .as_ref()
                    .is_some_and(|s| s.uri.path().starts_with(path))
            })
            .collect()
    }

    fn for_owner(&self, owner: &str) -> Vec<Trace> {
        self.traces()
            .into_iter()
            .filter(|t| {
                t.start
                    .as_ref()
                    .and_then(|s| s.owner.as_ref())
                    .is_some_and(|o| o.as_str() == owner)
            })
            .collect()
    }

    /// Wait until `count` traces matching `select` have ended.
    async fn ended(&self, count: usize, select: impl Fn(&Self) -> Vec<Trace>) -> Vec<Trace> {
        for _ in 0..200 {
            let traces = select(self);
            if traces.len() >= count && traces.iter().all(|t| t.end.is_some()) {
                return traces;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("traces did not end: {:#?}", select(self));
    }
}

struct Installed {
    recording: Arc<Recording>,
    _lock: MutexGuard<'static, ()>,
}

impl Installed {
    fn new() -> Self {
        let lock = OBSERVER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let recording = Arc::new(Recording::default());
        set_network_observer(Some(recording.clone()));
        Self {
            recording,
            _lock: lock,
        }
    }
}

impl Drop for Installed {
    fn drop(&mut self) {
        set_network_observer(None);
    }
}

fn get_request(url: &str) -> http::Request<BoxBody<Bytes, std::io::Error>> {
    http::Request::builder()
        .method("GET")
        .uri(url)
        .body(Full::new(Bytes::new()).map_err(|e| match e {}).boxed())
        .unwrap()
}

fn run<F: std::future::Future<Output = ()>>(f: F) {
    crate::RongExecutor::global().handle().block_on(f);
}

fn owner(name: &str) -> NetworkOwner {
    NetworkOwner::new(name)
}

#[test]
fn small_body_reports_full_lifecycle_in_order() {
    let installed = Installed::new();
    run(async {
        let addr = spawn_server().await;
        let url = format!("http://{addr}/small");
        let response = scope_network_owner(owner("small"), async {
            send(get_request(&url), RequestOptions::new()).await
        })
        .await
        .unwrap();
        assert!(matches!(response.body, HttpBody::Small(_)));
        assert_eq!(collect_body(response.body).await.unwrap(), "hello");

        let traces = installed.recording.ended(1, |r| r.for_owner("small")).await;
        assert_eq!(traces.len(), 1);
        let t = &traces[0];
        let start = t.start.as_ref().unwrap();
        assert_eq!(start.kind, NetworkRequestKind::Other);
        assert_eq!(start.method, Method::GET);
        assert_eq!(start.uri, url.parse::<Uri>().unwrap());
        assert_eq!(start.body_size, Some(0));
        assert_eq!(start.redirected_from, None);
        let head = t.head.as_ref().unwrap();
        assert_eq!(head.status, StatusCode::OK);
        assert_eq!(head.version, Version::HTTP_11);
        assert_eq!(head.headers[header::CONTENT_LENGTH], "5");
        let sent = head
            .request_sent
            .expect("GET request_sent should be stamped when hyper checks body");
        assert!(sent <= head.time_to_first_byte);
        assert_eq!(t.body, b"hello");
        let end = t.end.as_ref().unwrap();
        assert_eq!(end.outcome, NetworkOutcome::Completed);
        assert_eq!(end.response_bytes, 5);
        assert!(end.duration >= head.time_to_first_byte);
        assert_eq!(t.order.first(), Some(&"start"));
        assert_eq!(t.order.get(1), Some(&"head"));
        assert_eq!(t.order.last(), Some(&"end"));
    });
}

#[test]
fn large_streamed_body_is_teed_without_changing_app_bytes() {
    let installed = Installed::new();
    run(async {
        let addr = spawn_server().await;
        let url = format!("http://{addr}/large");
        for (label, coalesce) in [("large-coalesced", true), ("large-raw", false)] {
            let response = scope_network_owner(owner(label), async {
                if coalesce {
                    send_with_small_body_limit(get_request(&url), 256 * 1024, RequestOptions::new())
                        .await
                } else {
                    send_stream(get_request(&url), RequestOptions::new()).await
                }
            })
            .await
            .unwrap();
            assert!(matches!(response.body, HttpBody::Stream(_)));
            let app_bytes = collect_body(response.body).await.unwrap();
            assert_eq!(app_bytes.as_ref(), large_payload().as_slice());

            let traces = installed.recording.ended(1, |r| r.for_owner(label)).await;
            let t = &traces[0];
            assert_eq!(t.body, app_bytes.as_ref(), "{label}");
            assert!(t.chunks > 1, "{label}: expected many wire chunks");
            let end = t.end.as_ref().unwrap();
            assert_eq!(end.outcome, NetworkOutcome::Completed);
            assert_eq!(end.response_bytes, LARGE_LEN as u64);
        }
    });
}

#[test]
fn gzip_body_is_reported_as_wire_bytes() {
    let installed = Installed::new();
    run(async {
        let addr = spawn_server().await;
        let response = scope_network_owner(owner("gzip"), async {
            send(
                get_request(&format!("http://{addr}/gzip")),
                RequestOptions::new(),
            )
            .await
        })
        .await
        .unwrap();
        let app_bytes = collect_body(response.body).await.unwrap();
        // rong_rt never decodes; fetch does that above this layer.
        assert_eq!(app_bytes.as_ref(), gzip_payload().as_slice());

        let traces = installed.recording.ended(1, |r| r.for_owner("gzip")).await;
        let t = &traces[0];
        assert_eq!(t.body, gzip_payload());
        assert_eq!(&t.body[..2], &[0x1f, 0x8b]);
        assert_eq!(
            t.head.as_ref().unwrap().headers[header::CONTENT_ENCODING],
            "gzip"
        );
    });
}

#[test]
fn request_body_is_reported() {
    let installed = Installed::new();
    run(async {
        let addr = spawn_server().await;
        let payload = br#"{"hello":"observer"}"#;
        let response = scope_network_owner(owner("echo"), async {
            post_json_bytes(
                &format!("http://{addr}/echo"),
                payload,
                None,
                RequestOptions::new(),
            )
            .await
        })
        .await
        .unwrap();
        assert_eq!(response.body.as_ref(), payload);

        let traces = installed.recording.ended(1, |r| r.for_owner("echo")).await;
        let t = &traces[0];
        let start = t.start.as_ref().unwrap();
        assert_eq!(start.method, Method::POST);
        assert_eq!(start.body_size, Some(payload.len() as u64));
        assert_eq!(start.headers[header::CONTENT_TYPE], "application/json");
        assert_eq!(t.request_body, payload);
        assert_eq!(t.body, payload);
        assert!(!t.request_chunk_times.is_empty());
        let head = t.head.as_ref().unwrap();
        let sent = head
            .request_sent
            .expect("POST request_sent should be stamped after body finishes");
        assert!(sent <= head.time_to_first_byte);
        let head_at = start.started_at + head.time_to_first_byte;
        assert!(t.request_chunk_times.iter().all(|at| *at <= head_at));
    });
}

#[test]
fn chunk_stamps_follow_arrival_time() {
    let installed = Installed::new();
    run(async {
        let addr = spawn_server().await;
        let response = scope_network_owner(owner("stamped"), async {
            send_stream(
                get_request(&format!("http://{addr}/slow/4")),
                RequestOptions::new(),
            )
            .await
        })
        .await
        .unwrap();
        collect_body(response.body).await.unwrap();

        let traces = installed
            .recording
            .ended(1, |r| r.for_owner("stamped"))
            .await;
        let t = &traces[0];
        let times = &t.response_chunk_times;
        assert_eq!(times.len(), t.chunks);
        assert!(times.len() >= 2, "{t:#?}");
        // The server sleeps 30 ms per chunk; the stamps must show it.
        assert!(
            *times.last().unwrap() - times[0]
                >= Duration::from_millis(20 * (times.len() as u64 - 1)),
            "{times:?}"
        );
    });
}

#[test]
fn connection_refused_reports_failure() {
    let installed = Installed::new();
    run(async {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);

        let err = scope_network_owner(owner("refused"), async {
            send(
                get_request(&format!("http://{addr}/nothing")),
                RequestOptions::new(),
            )
            .await
        })
        .await
        .err()
        .expect("connection must be refused");

        let traces = installed
            .recording
            .ended(1, |r| r.for_owner("refused"))
            .await;
        let t = &traces[0];
        assert!(t.head.is_none());
        match &t.end.as_ref().unwrap().outcome {
            NetworkOutcome::Failed(message) => assert_eq!(message, err.message()),
            other => panic!("expected failure, got {other:?}"),
        }
    });
}

#[test]
fn abort_mid_stream_reports_aborted() {
    let installed = Installed::new();
    run(async {
        let addr = spawn_server().await;
        let (abort_tx, abort_rx) = oneshot::channel();
        let response = scope_network_owner(owner("abort"), async {
            send_stream(
                get_request(&format!("http://{addr}/slow/1000")),
                RequestOptions::new().with_abort(abort_rx),
            )
            .await
        })
        .await
        .unwrap();
        let HttpBody::Stream(mut rx) = response.body else {
            panic!("expected stream");
        };
        let first = rx.recv().await.unwrap().unwrap();
        assert!(first.starts_with(b"tick-0;"));
        abort_tx.send(()).unwrap();
        let mut saw_abort = false;
        while let Some(item) = rx.recv().await {
            if let Err(e) = item {
                assert_eq!(e, "aborted");
                saw_abort = true;
            }
        }
        assert!(saw_abort);

        let traces = installed.recording.ended(1, |r| r.for_owner("abort")).await;
        let end = traces[0].end.as_ref().unwrap();
        assert_eq!(end.outcome, NetworkOutcome::Aborted);
        assert!(end.response_bytes >= first.len() as u64);
    });
}

#[test]
fn dropping_the_response_reports_dropped() {
    let installed = Installed::new();
    run(async {
        let addr = spawn_server().await;
        let response = scope_network_owner(owner("dropped"), async {
            send_stream(
                get_request(&format!("http://{addr}/slow/1000")),
                RequestOptions::new(),
            )
            .await
        })
        .await
        .unwrap();
        let HttpBody::Stream(mut rx) = response.body else {
            panic!("expected stream");
        };
        rx.recv().await.unwrap().unwrap();
        drop(rx);

        let traces = installed
            .recording
            .ended(1, |r| r.for_owner("dropped"))
            .await;
        assert_eq!(
            traces[0].end.as_ref().unwrap().outcome,
            NetworkOutcome::Dropped
        );
    });
}

#[test]
fn sse_stream_reports_kind_owner_and_wire_chunks() {
    let installed = Installed::new();
    run(async {
        let addr = spawn_server().await;
        let options = crate::sse::SseConnectOptions::new(format!("http://{addr}/sse"))
            .unwrap()
            .with_reconnect(crate::sse::SseReconnectOptions {
                enabled: false,
                ..Default::default()
            });
        // Owner captured synchronously, before the worker hops to the executor.
        let mut conn =
            sync_scope_network_owner(owner("sse"), || crate::sse::connect_sse(options, None))
                .unwrap();
        conn.opened().await.unwrap();
        let first = conn.events.recv().await.unwrap().unwrap();
        let second = conn.events.recv().await.unwrap().unwrap();
        assert_eq!(
            (first.data.as_str(), second.data.as_str()),
            ("hello", "world")
        );

        let traces = installed.recording.ended(1, |r| r.for_owner("sse")).await;
        let t = &traces[0];
        let start = t.start.as_ref().unwrap();
        assert_eq!(start.kind, NetworkRequestKind::Sse);
        assert_eq!(start.headers[header::ACCEPT], "text/event-stream");
        assert_eq!(t.body, SSE_TEXT.as_bytes());
        assert_eq!(t.end.as_ref().unwrap().outcome, NetworkOutcome::Completed);
    });
}

#[test]
fn download_redirect_chain_reports_hops_in_order() {
    let installed = Installed::new();
    run(async {
        let addr = spawn_server().await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.txt");
        scope_network_owner(owner("download"), async {
            crate::download::download(
                crate::download::DownloadOptions::new(format!("http://{addr}/redirect/2"), &dest),
                None,
            )
            .await
        })
        .await
        .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"hello");

        let traces = installed
            .recording
            .ended(4, |r| r.for_owner("download"))
            .await;
        let paths: Vec<_> = traces
            .iter()
            .map(|t| t.start.as_ref().unwrap().uri.path().to_string())
            .collect();
        assert_eq!(
            paths,
            ["/redirect/2", "/redirect/1", "/redirect/0", "/small"]
        );
        for (i, t) in traces.iter().enumerate() {
            let start = t.start.as_ref().unwrap();
            assert_eq!(start.kind, NetworkRequestKind::Download);
            let previous = (i > 0).then(|| traces[i - 1].start.as_ref().unwrap().id);
            assert_eq!(start.redirected_from, previous);
            let head = t.head.as_ref().unwrap();
            if i < 3 {
                // The hop's head carries everything a redirect event would.
                assert_eq!(head.status, StatusCode::FOUND);
                let next = traces[i + 1].start.as_ref().unwrap();
                assert_eq!(head.headers[header::LOCATION], next.uri.path());
            } else {
                assert_eq!(head.status, StatusCode::OK);
                assert_eq!(t.body, b"hello");
            }
        }
    });
}

#[test]
fn upload_reports_streamed_request_body() {
    let installed = Installed::new();
    run(async {
        let addr = spawn_server().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("payload.bin");
        let payload: Vec<u8> = (0..200_000u32).map(|i| (i % 7) as u8).collect();
        std::fs::write(&path, &payload).unwrap();

        let response = scope_network_owner(owner("upload"), async {
            crate::upload::upload(
                crate::upload::UploadOptions::new(format!("http://{addr}/upload"), &path),
                None,
            )
            .await
        })
        .await
        .unwrap();
        assert_eq!(response.body, payload.len().to_string());

        let traces = installed
            .recording
            .ended(1, |r| r.for_owner("upload"))
            .await;
        let t = &traces[0];
        assert_eq!(t.start.as_ref().unwrap().kind, NetworkRequestKind::Upload);
        assert_eq!(t.request_body, payload);
    });
}

#[test]
fn concurrent_requests_keep_their_owners() {
    let installed = Installed::new();
    run(async {
        let addr = spawn_server().await;
        let tasks: Vec<_> = (0..16)
            .map(|i| {
                let url = format!("http://{addr}/small?n={i}");
                tokio::spawn(scope_network_owner(
                    owner(&format!("concurrent-{i}")),
                    async move {
                        let resp = send(get_request(&url), RequestOptions::new())
                            .await
                            .unwrap();
                        collect_body(resp.body).await.unwrap()
                    },
                ))
            })
            .collect();
        for task in tasks {
            assert_eq!(task.await.unwrap(), "hello");
        }

        let traces = installed
            .recording
            .ended(16, |r| {
                r.for_path("/small")
                    .into_iter()
                    .filter(|t| {
                        t.start
                            .as_ref()
                            .unwrap()
                            .owner
                            .as_ref()
                            .is_some_and(|o| o.as_str().starts_with("concurrent-"))
                    })
                    .collect()
            })
            .await;
        assert_eq!(traces.len(), 16);
        for t in &traces {
            let start = t.start.as_ref().unwrap();
            let n = start.uri.query().unwrap().trim_start_matches("n=");
            assert_eq!(
                start.owner.as_ref().unwrap().as_str(),
                format!("concurrent-{n}")
            );
            assert_eq!(t.body, b"hello");
        }
    });
}

#[test]
fn explicit_tag_overrides_scope_owner() {
    let installed = Installed::new();
    run(async {
        let addr = spawn_server().await;
        let mut request = get_request(&format!("http://{addr}/small?tagged"));
        let tag =
            NetworkRequestTag::new(NetworkRequestKind::Fetch).with_owner(Some(owner("tagged")));
        let id = tag.id;
        tag.insert_into(&mut request);
        scope_network_owner(owner("scope"), async {
            send(request, RequestOptions::new()).await.unwrap();
        })
        .await;

        let traces = installed
            .recording
            .ended(1, |r| r.for_owner("tagged"))
            .await;
        let start = traces[0].start.as_ref().unwrap();
        assert_eq!(start.id, id);
        assert_eq!(start.kind, NetworkRequestKind::Fetch);
        assert!(installed.recording.for_owner("scope").is_empty());
    });
}

#[test]
fn owner_scopes_nest_and_end() {
    assert_eq!(current_network_owner(), None);
    sync_scope_network_owner(owner("outer"), || {
        assert_eq!(current_network_owner(), Some(owner("outer")));
        sync_scope_network_owner(owner("inner"), || {
            assert_eq!(current_network_owner(), Some(owner("inner")));
        });
        assert_eq!(current_network_owner(), Some(owner("outer")));
    });
    assert_eq!(current_network_owner(), None);
}

#[test]
fn removed_observer_sees_nothing_and_behavior_is_unchanged() {
    let installed = Installed::new();
    run(async {
        let addr = spawn_server().await;
        let url = format!("http://{addr}/large?phase=");
        let before = send(get_request(&format!("{url}on")), RequestOptions::new())
            .await
            .unwrap();
        let before = collect_body(before.body).await.unwrap();
        installed
            .recording
            .ended(1, |r| {
                r.for_path("/large")
                    .into_iter()
                    .filter(|t| t.start.as_ref().unwrap().uri.port_u16() == Some(addr.port()))
                    .collect()
            })
            .await;

        set_network_observer(None);
        assert!(!network_observer_installed());
        let after = send(get_request(&format!("{url}off")), RequestOptions::new())
            .await
            .unwrap();
        let after = collect_body(after.body).await.unwrap();
        assert_eq!(before, after);
        assert_eq!(after.as_ref(), large_payload().as_slice());

        let traces: Vec<_> = installed
            .recording
            .for_path("/large")
            .into_iter()
            .filter(|t| {
                let uri = &t.start.as_ref().unwrap().uri;
                uri.port_u16() == Some(addr.port())
            })
            .collect();
        assert_eq!(traces.len(), 1);
        assert_eq!(
            traces[0].start.as_ref().unwrap().uri.query(),
            Some("phase=on")
        );
    });
}

#[test]
fn in_flight_request_keeps_reporting_after_observer_removal() {
    let installed = Installed::new();
    run(async {
        let addr = spawn_server().await;
        let response = scope_network_owner(owner("in-flight"), async {
            send_stream(
                get_request(&format!("http://{addr}/slow/5")),
                RequestOptions::new(),
            )
            .await
        })
        .await
        .unwrap();
        set_network_observer(None);
        let body = collect_body(response.body).await.unwrap();
        assert_eq!(body, "tick-0;tick-1;tick-2;tick-3;tick-4;");

        let traces = installed
            .recording
            .ended(1, |r| r.for_owner("in-flight"))
            .await;
        assert_eq!(traces[0].body, body.as_ref());
        assert_eq!(
            traces[0].end.as_ref().unwrap().outcome,
            NetworkOutcome::Completed
        );
    });
}

struct DenyAll;

impl crate::http::NetworkAccessGuard for DenyAll {
    fn check_access(&self, _uri: &Uri) -> Result<(), crate::http::HttpError> {
        Err(crate::http::HttpError::access_denied("denied by policy"))
    }
}

struct DenyLoopback;

impl crate::http::NetworkAccessGuard for DenyLoopback {
    fn check_access(&self, _uri: &Uri) -> Result<(), crate::http::HttpError> {
        Ok(())
    }

    fn check_resolved_address(
        &self,
        _host: &str,
        address: std::net::IpAddr,
    ) -> Result<(), crate::http::HttpError> {
        assert!(address.is_loopback());
        Err(crate::http::HttpError::access_denied("denied by address"))
    }
}

/// Found while connecting, after the request was reported as started.
#[test]
fn a_denied_address_reports_blocked() {
    let installed = Installed::new();
    run(async {
        let addr = spawn_server().await;
        scope_network_owner(owner("blocked-address"), async {
            let err = send(
                get_request(&format!("http://localhost:{}/small", addr.port())),
                RequestOptions::new().with_network_access_guard(Arc::new(DenyLoopback)),
            )
            .await
            .err()
            .expect("guard must deny");
            assert_eq!(err.kind(), crate::http::HttpErrorKind::AccessDenied);
        })
        .await;

        let traces = installed
            .recording
            .ended(1, |r| r.for_owner("blocked-address"))
            .await;
        assert_eq!(traces.len(), 1);
        assert_eq!(traces[0].order, ["start", "end"]);
        assert_eq!(
            traces[0].end.as_ref().unwrap().outcome,
            NetworkOutcome::Blocked("denied by address".to_string())
        );
    });
}

#[test]
fn guard_denied_requests_report_blocked() {
    let installed = Installed::new();
    run(async {
        let addr = spawn_server().await;
        let deny = || Arc::new(DenyAll) as Arc<dyn crate::http::NetworkAccessGuard>;
        let dir = tempfile::tempdir().unwrap();
        let upload_path = dir.path().join("payload.bin");
        std::fs::write(&upload_path, b"payload").unwrap();

        scope_network_owner(owner("blocked"), async {
            let err = send(
                get_request(&format!("http://{addr}/small?send")),
                RequestOptions::new().with_network_access_guard(deny()),
            )
            .await
            .err()
            .expect("guard must deny");
            assert_eq!(err.kind(), crate::http::HttpErrorKind::AccessDenied);

            crate::http::scope_network_access_guard(deny(), async {
                crate::download::download(
                    crate::download::DownloadOptions::new(
                        format!("http://{addr}/small?download"),
                        dir.path().join("out.txt"),
                    ),
                    None,
                )
                .await
                .unwrap_err();
                crate::upload::upload(
                    crate::upload::UploadOptions::new(
                        format!("http://{addr}/upload?upload"),
                        &upload_path,
                    ),
                    None,
                )
                .await
                .unwrap_err();
                let options =
                    crate::sse::SseConnectOptions::new(format!("http://{addr}/sse?sse")).unwrap();
                let mut conn = crate::sse::connect_sse(options, None).unwrap();
                conn.opened().await.unwrap_err();
            })
            .await;
        })
        .await;

        let traces = installed
            .recording
            .ended(4, |r| r.for_owner("blocked"))
            .await;
        assert_eq!(traces.len(), 4);
        let mut kinds = Vec::new();
        for t in &traces {
            let start = t.start.as_ref().unwrap();
            assert_eq!(t.order, ["start", "end"]);
            assert_eq!(start.uri.port_u16(), Some(addr.port()));
            assert_eq!(
                t.end.as_ref().unwrap().outcome,
                NetworkOutcome::Blocked("denied by policy".to_string())
            );
            kinds.push((start.kind, start.uri.query().unwrap().to_string()));
        }
        assert_eq!(
            kinds,
            [
                (NetworkRequestKind::Other, "send".to_string()),
                (NetworkRequestKind::Download, "download".to_string()),
                (NetworkRequestKind::Upload, "upload".to_string()),
                (NetworkRequestKind::Sse, "sse".to_string()),
            ]
        );
    });
}

#[test]
fn upload_body_size_falls_back_to_content_length() {
    let installed = Installed::new();
    run(async {
        let addr = spawn_server().await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sized.bin");
        std::fs::write(&path, vec![1u8; 1234]).unwrap();
        scope_network_owner(owner("sized"), async {
            crate::upload::upload(
                crate::upload::UploadOptions::new(format!("http://{addr}/upload"), &path),
                None,
            )
            .await
            .unwrap();
        })
        .await;
        let traces = installed.recording.ended(1, |r| r.for_owner("sized")).await;
        let start = traces[0].start.as_ref().unwrap();
        assert_eq!(start.body_size, Some(1234));
        // hyper stops polling a sized stream at its declared length.
        let head = traces[0].head.as_ref().unwrap();
        let sent = head
            .request_sent
            .expect("a sized streamed upload must report request_sent");
        assert!(sent <= head.time_to_first_byte);
        assert!(start.started_at_system <= std::time::SystemTime::now());
    });
}

#[test]
fn fresh_and_reused_connections_report_connect_timings_and_remote_addr() {
    let installed = Installed::new();
    run(async {
        let addr = spawn_server().await;
        let url = format!("http://{addr}/small");
        let r1 = scope_network_owner(owner("conn-timing"), async {
            send(get_request(&url), RequestOptions::new()).await
        })
        .await
        .unwrap();
        assert_eq!(collect_body(r1.body).await.unwrap(), "hello");

        let r2 = scope_network_owner(owner("conn-timing"), async {
            send(get_request(&url), RequestOptions::new()).await
        })
        .await
        .unwrap();
        assert_eq!(collect_body(r2.body).await.unwrap(), "hello");

        let traces = installed
            .recording
            .ended(2, |r| r.for_owner("conn-timing"))
            .await;
        assert_eq!(traces.len(), 2);

        let first = traces[0].head.as_ref().unwrap();
        assert!(
            !first.connection_reused,
            "first request must open a new connection"
        );
        assert!(
            first.connect.is_some(),
            "fresh connection must report TCP connect timing"
        );
        assert!(first.tls.is_none(), "plain HTTP must not report TLS timing");
        assert_eq!(first.remote_addr, Some(addr));

        let second = traces[1].head.as_ref().unwrap();
        assert!(
            second.connection_reused,
            "second request should reuse keep-alive connection"
        );
        assert!(
            second.connect.is_none(),
            "reused connection has no TCP connect phase"
        );
        assert!(second.dns.is_none(), "reused connection has no DNS phase");
        assert!(second.tls.is_none(), "reused connection has no TLS phase");
        assert_eq!(second.remote_addr, Some(addr));
    });
}

#[test]
fn a_resolved_host_reports_dns_timing() {
    let installed = Installed::new();
    run(async {
        let addr = spawn_server().await;
        let url = format!("http://localhost:{}/small", addr.port());
        let response = scope_network_owner(owner("dns-timing"), async {
            send(get_request(&url), RequestOptions::new()).await
        })
        .await
        .unwrap();
        assert_eq!(collect_body(response.body).await.unwrap(), "hello");

        let traces = installed
            .recording
            .ended(1, |r| r.for_owner("dns-timing"))
            .await;
        let head = traces[0].head.as_ref().unwrap();
        assert!(head.dns.is_some(), "a named host must report DNS timing");
        assert!(head.connect.is_some());
        assert!(!head.connection_reused);
        assert_eq!(head.remote_addr, Some(addr));
    });
}

/// A live loopback connection's addresses, as hyper reports them.
async fn loopback_info(addr: SocketAddr) -> (impl Send, HttpInfo) {
    let mut connector = HttpConnector::new();
    let url: Uri = format!("http://{addr}/").parse().unwrap();
    std::future::poll_fn(|cx| connector.poll_ready(cx))
        .await
        .unwrap();
    let conn = connector.call(url).await.unwrap();
    let mut extensions = http::Extensions::new();
    conn.connected().get_extras(&mut extensions);
    let info = extensions.remove().unwrap();
    (conn, info)
}

#[test]
fn connect_phases_are_split_and_dropped_for_another_connection() {
    run(async {
        let addr = spawn_server().await;
        // Both stay open, so their local addresses differ.
        let (_opened_conn, opened) = loopback_info(addr).await;
        let (_pooled_conn, pooled) = loopback_info(addr).await;
        let ms = Duration::from_millis;

        let timings = ConnectTimings::default();
        timings.record_dns(ms(10), None);
        timings.record_tcp(ms(30), Some(addr));
        timings.record_connected(ms(70), true, Some(&opened));

        let own = timings.snapshot(Some(&opened));
        assert_eq!(own.dns, Some(ms(10)));
        assert_eq!(own.connect, Some(ms(20)));
        assert_eq!(own.tls, Some(ms(40)));
        assert!(!own.connection_reused);

        // The pool served the request from another connection.
        let other = timings.snapshot(Some(&pooled));
        assert!(other.connection_reused);
        assert_eq!((other.dns, other.connect, other.tls), (None, None, None));
        assert_eq!(other.remote_addr, Some(addr));

        // A retry starts over.
        timings.begin_attempt();
        let cleared = timings.snapshot(None);
        assert!(cleared.connection_reused);
        assert_eq!(
            (cleared.dns, cleared.connect, cleared.tls),
            (None, None, None)
        );
    });
}
