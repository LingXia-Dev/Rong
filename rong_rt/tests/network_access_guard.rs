//! Whatever sends the request, the guard judges the address a name resolves to before
//! anything connects to it.
#![cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]

use bytes::Bytes;
use http::Request;
use http_body_util::{BodyExt, Full, combinators::BoxBody};
use rong_rt::RongExecutor;
use rong_rt::download::{DownloadOptions, download, spawn_download};
use rong_rt::http::{
    HttpError, HttpErrorKind, NetworkAccessGuard, RequestOptions, Uri, collect_body,
    resolve_guarded, scope_network_access_guard, send, send_bytes, send_stream,
    sync_scope_network_access_guard,
};
use rong_rt::sse::{SseConnectOptions, SseErrorKind, SseReconnectOptions, connect_sse};
use rong_rt::upload::{UploadOptions, upload};
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const REFUSAL: &str = "localhost is on this device";

/// Allows every URL, notes each address it is asked about, and refuses those of one host.
struct Addresses {
    refuses: Option<&'static str>,
    seen: Mutex<Vec<(String, IpAddr)>>,
}

impl Addresses {
    fn refusing() -> Arc<Self> {
        Self::new(Some("localhost"))
    }

    fn allowing() -> Arc<Self> {
        Self::new(None)
    }

    fn new(refuses: Option<&'static str>) -> Arc<Self> {
        Arc::new(Self {
            refuses,
            seen: Mutex::default(),
        })
    }

    fn seen(&self) -> Vec<(String, IpAddr)> {
        self.seen.lock().unwrap().clone()
    }
}

impl NetworkAccessGuard for Addresses {
    fn check_access(&self, _uri: &Uri) -> Result<(), HttpError> {
        Ok(())
    }

    fn check_resolved_address(&self, host: &str, address: IpAddr) -> Result<(), HttpError> {
        self.seen.lock().unwrap().push((host.to_string(), address));
        if self.refuses == Some(host) {
            // Any error refuses, whatever its kind.
            return Err(format!("{host} is on this device").into());
        }
        Ok(())
    }
}

/// Counts the connections it accepts. `/to/<port>` redirects to that port by name and `/events`
/// sends one event and hangs up; any other path answers `hello` and keeps the connection open.
struct Server {
    port: u16,
    accepted: Arc<AtomicUsize>,
}

impl Server {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let count = accepted.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                count.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(serve(socket));
            }
        });
        Self { port, accepted }
    }

    fn by_name(&self, path: &str) -> String {
        format!("http://localhost:{}{path}", self.port)
    }

    /// Not refused along with the name.
    fn by_address(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
}

async fn serve(mut socket: TcpStream) {
    let mut received = Vec::new();
    loop {
        let Some(end) = received.windows(4).position(|end| end == b"\r\n\r\n") else {
            if socket.read_buf(&mut received).await.unwrap_or(0) == 0 {
                return;
            }
            continue;
        };
        let request: Vec<u8> = received.drain(..end + 4).collect();
        let request = String::from_utf8_lossy(&request);
        let path = request.split(' ').nth(1).unwrap_or_default();
        if path == "/events" {
            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close";
            let _ = socket
                .write_all(format!("{head}\r\n\r\ndata: hi\n\n").as_bytes())
                .await;
            let _ = socket.shutdown().await;
            return;
        }
        let answer = match path.strip_prefix("/to/") {
            Some(port) => format!(
                "HTTP/1.1 302 Found\r\nlocation: http://localhost:{port}/\r\ncontent-length: 0\r\n\r\n"
            ),
            None => "HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\nhello".to_string(),
        };
        if socket.write_all(answer.as_bytes()).await.is_err() {
            return;
        }
    }
}

fn get(url: &str) -> Request<BoxBody<Bytes, std::io::Error>> {
    Request::builder()
        .uri(url)
        .body(
            Full::new(Bytes::new())
                .map_err(|never| match never {})
                .boxed(),
        )
        .unwrap()
}

fn block_on<F: Future>(future: F) -> F::Output {
    RongExecutor::global().handle().block_on(async {
        tokio::time::timeout(Duration::from_secs(30), future)
            .await
            .expect("the test must end")
    })
}

fn options(guard: &Arc<Addresses>) -> RequestOptions {
    RequestOptions::new().with_network_access_guard(guard.clone())
}

fn assert_refused<T>(result: Result<T, HttpError>) {
    let Err(error) = result else {
        panic!("the guard must refuse");
    };
    assert_eq!(error.kind(), HttpErrorKind::AccessDenied);
    assert_eq!(error.message(), REFUSAL);
}

#[test]
fn a_request_to_a_refused_address_never_connects() {
    block_on(async {
        let server = Server::start().await;
        let url = server.by_name("/");
        let guard = Addresses::refusing();

        assert_refused(send(get(&url), options(&guard)).await);
        assert_refused(send_bytes(get(&url), options(&guard)).await);
        assert_refused(send_stream(get(&url), options(&guard)).await);
        let scoped =
            scope_network_access_guard(guard.clone(), send_bytes(get(&url), RequestOptions::new()));
        assert_refused(scoped.await);
        let secure = url.replace("http:", "https:");
        assert_refused(send(get(&secure), options(&guard)).await);

        assert_eq!(server.accepted(), 0);
        assert_eq!(guard.seen().len(), 5, "the first refusal is the answer");
    });
}

#[test]
fn an_allowed_address_connects() {
    block_on(async {
        let server = Server::start().await;
        let guard = Addresses::allowing();
        let response = send_bytes(get(&server.by_name("/")), options(&guard))
            .await
            .unwrap();
        assert_eq!(response.body, "hello");

        let seen = guard.seen();
        assert!(!seen.is_empty());
        for (host, address) in seen {
            assert_eq!(host, "localhost");
            assert!(address.is_loopback());
        }
    });
}

#[test]
fn an_address_in_the_url_is_judged_too() {
    block_on(async {
        let server = Server::start().await;
        let guard = Addresses::allowing();
        let response = send(get(&server.by_address("/")), options(&guard))
            .await
            .unwrap();
        assert_eq!(collect_body(response.body).await.unwrap(), "hello");
        let loopback = IpAddr::from([127, 0, 0, 1]);
        assert_eq!(guard.seen(), [("127.0.0.1".to_string(), loopback)]);

        let connections = server.accepted();
        for host in ["127.0.0.1", "::1", "::ffff:127.0.0.1"] {
            let guard = Addresses::new(Some(host));
            let url = match host.contains(':') {
                true => format!("http://[{host}]:{}/", server.port),
                false => server.by_address("/"),
            };
            let error = send(get(&url), options(&guard)).await.err().unwrap();
            assert_eq!(error.kind(), HttpErrorKind::AccessDenied);
            assert!(guard.seen()[0].1.is_loopback(), "{host}");
        }
        assert_eq!(server.accepted(), connections);
    });
}

/// The guarded request must not ride a connection someone else opened, nor leave its guard behind.
#[test]
fn requests_around_a_guarded_one_keep_their_own_policy() {
    block_on(async {
        let server = Server::start().await;
        let url = server.by_name("/");
        let unguarded = || send_bytes(get(&url), RequestOptions::new());

        assert_eq!(unguarded().await.unwrap().body, "hello");
        let connections = server.accepted();
        assert_refused(send_bytes(get(&url), options(&Addresses::refusing())).await);
        assert_eq!(server.accepted(), connections);
        assert_eq!(unguarded().await.unwrap().body, "hello");
    });
}

#[test]
fn concurrent_requests_keep_their_own_guards() {
    block_on(async {
        let server = Server::start().await;
        let url = server.by_name("/");
        let requests = (0..8).map(|index| {
            let guard = Addresses::new((index % 2 == 0).then_some("localhost"));
            let request = send_bytes(get(&url), options(&guard));
            async move { (guard.refuses.is_some(), request.await) }
        });
        for (refuses, result) in futures::future::join_all(requests).await {
            if refuses {
                assert_refused(result);
            } else {
                assert_eq!(result.unwrap().body, "hello");
            }
        }
    });
}

#[test]
fn a_download_judges_every_hop() {
    block_on(async {
        let server = Server::start().await;
        let entry = Server::start().await;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("file.bin");
        let fetch = |url: String, guard: Arc<Addresses>| {
            scope_network_access_guard(guard, download(DownloadOptions::new(url, &dest), None))
        };

        let error = fetch(server.by_name("/"), Addresses::refusing())
            .await
            .unwrap_err();
        assert_eq!(error, REFUSAL);
        assert_eq!(server.accepted(), 0);

        let queued = scope_network_access_guard(Addresses::refusing(), async {
            let task = spawn_download(DownloadOptions::new(server.by_name("/"), &dest), None);
            task.unwrap().await
        });
        assert_eq!(queued.await.unwrap().unwrap_err(), REFUSAL);
        assert_eq!(server.accepted(), 0);

        let redirect = entry.by_address(&format!("/to/{}", server.port));
        let error = fetch(redirect.clone(), Addresses::refusing())
            .await
            .unwrap_err();
        assert_eq!(error, REFUSAL);
        assert_eq!((entry.accepted(), server.accepted()), (1, 0));
        assert!(!dest.exists());

        fetch(redirect, Addresses::allowing()).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"hello");
    });
}

#[test]
fn an_upload_to_a_refused_address_never_connects() {
    block_on(async {
        let server = Server::start().await;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file.bin");
        std::fs::write(&file, b"content").unwrap();

        let task = upload(UploadOptions::new(server.by_name("/"), &file), None);
        let error = scope_network_access_guard(Addresses::refusing(), task)
            .await
            .unwrap_err();
        assert_eq!(error, format!("upload request failed: {REFUSAL}"));
        assert_eq!(server.accepted(), 0);
    });
}

/// Reconnecting is on, so a refusal taken for a failed connection would be retried forever.
#[test]
fn a_refused_sse_connection_is_final() {
    block_on(async {
        let server = Server::start().await;
        let guard = Addresses::refusing();
        let options = SseConnectOptions::new(server.by_name("/events")).unwrap();
        let mut connection =
            sync_scope_network_access_guard(guard.clone(), || connect_sse(options, None)).unwrap();

        let error = connection.opened().await.unwrap_err();
        assert_eq!(error.kind, SseErrorKind::AccessDenied);
        assert_eq!(error.message, format!("sse request failed: {REFUSAL}"));
        assert_eq!(connection.events.recv().await, Some(Err(error)));
        assert_eq!(connection.events.recv().await, None);
        assert_eq!(guard.seen().len(), 1);
        assert_eq!(server.accepted(), 0);
    });
}

#[test]
fn a_refused_address_is_final_until_a_stream_has_opened() {
    block_on(async {
        let guard = Arc::new(Attempts {
            made: AtomicUsize::new(0),
            refuses_url: |_| false,
            refuses_address: |attempt| attempt > 1,
        });
        // Nobody listens there, so the first attempt fails and is retried.
        let options = SseConnectOptions::new("http://localhost:1/events")
            .unwrap()
            .with_reconnect(SseReconnectOptions {
                base_delay: Duration::from_millis(10),
                ..Default::default()
            });
        let mut connection =
            sync_scope_network_access_guard(guard.clone(), || connect_sse(options, None)).unwrap();
        let error = connection.opened().await.unwrap_err();
        assert_eq!(error.kind, SseErrorKind::AccessDenied);
        assert_eq!(guard.made.load(Ordering::SeqCst), 2);
    });
}

/// Counts the attempts to connect, and refuses the URL or the address of those it is told to.
struct Attempts {
    made: AtomicUsize,
    refuses_url: fn(usize) -> bool,
    refuses_address: fn(usize) -> bool,
}

impl NetworkAccessGuard for Attempts {
    fn check_access(&self, _uri: &Uri) -> Result<(), HttpError> {
        let attempt = self.made.fetch_add(1, Ordering::SeqCst) + 1;
        if (self.refuses_url)(attempt) {
            return Err(HttpError::access_denied("the grant ended"));
        }
        Ok(())
    }

    fn check_resolved_address(&self, _host: &str, _address: IpAddr) -> Result<(), HttpError> {
        if (self.refuses_address)(self.made.load(Ordering::SeqCst)) {
            return Err(HttpError::access_denied("the name moved"));
        }
        Ok(())
    }
}

/// What the stream gives in order, `events` of them at most, then the attempts and connections made.
fn sse_outcome(
    refuses_url: fn(usize) -> bool,
    refuses_address: fn(usize) -> bool,
    max_retries: Option<u32>,
    events: usize,
) -> (Vec<Result<String, String>>, usize, usize) {
    block_on(async {
        let server = Server::start().await;
        let guard = Arc::new(Attempts {
            made: AtomicUsize::new(0),
            refuses_url,
            refuses_address,
        });
        let options = SseConnectOptions::new(server.by_name("/events"))
            .unwrap()
            .with_reconnect(SseReconnectOptions {
                base_delay: Duration::from_millis(10),
                max_retries,
                ..Default::default()
            });
        let mut connection =
            sync_scope_network_access_guard(guard.clone(), || connect_sse(options, None)).unwrap();
        connection.opened().await.unwrap();
        let mut got = Vec::new();
        while got.len() < events
            && let Some(event) = connection.events.recv().await
        {
            got.push(event.map(|event| event.data).map_err(|error| {
                assert_eq!(error.kind, SseErrorKind::AccessDenied);
                error.message
            }));
        }
        // In this order, since an attempt is counted before it connects.
        let connections = server.accepted();
        (got, guard.made.load(Ordering::SeqCst), connections)
    })
}

#[test]
fn an_sse_stream_outlives_a_name_that_resolves_badly_for_a_while() {
    let (got, attempts, connections) =
        sse_outcome(|_| false, |attempt| matches!(attempt, 2 | 3), None, 2);
    assert_eq!(got, [Ok("hi".to_string()), Ok("hi".to_string())]);
    assert!(attempts >= 4, "{attempts}");
    assert!(connections <= attempts - 2, "a refused address connected");
}

#[test]
fn an_sse_reconnection_never_connects_to_a_refused_address() {
    let (got, attempts, connections) = sse_outcome(|_| false, |attempt| attempt > 1, Some(2), 9);
    let refusal = "sse request failed: the name moved".to_string();
    assert_eq!(got, [Ok("hi".to_string()), Err(refusal)]);
    assert_eq!((attempts, connections), (3, 1));
}

#[test]
fn an_sse_reconnection_to_a_refused_url_is_final() {
    let (got, attempts, connections) = sse_outcome(|attempt| attempt > 1, |_| false, None, 9);
    let refusal = "sse request failed: the grant ended".to_string();
    assert_eq!(got, [Ok("hi".to_string()), Err(refusal)]);
    assert_eq!((attempts, connections), (2, 1));
}

/// For clients that open their own connections.
#[tokio::test]
async fn resolving_judges_every_address() {
    let resolve = async |guard: &Addresses, uri: &str| {
        resolve_guarded(guard, &uri.parse::<Uri>().unwrap()).await
    };

    let error = resolve(&Addresses::refusing(), "redis://localhost:6379/")
        .await
        .unwrap_err();
    assert_eq!(error.kind(), HttpErrorKind::AccessDenied);
    assert_eq!(error.message(), REFUSAL);

    let guard = Addresses::allowing();
    let addresses = resolve(&guard, "redis://localhost:6379/").await.unwrap();
    assert!(!addresses.is_empty());
    assert!(addresses.iter().all(IpAddr::is_loopback));
    let seen: Vec<IpAddr> = guard
        .seen()
        .into_iter()
        .map(|(_, address)| address)
        .collect();
    assert_eq!(seen, addresses);

    let guard = Addresses::allowing();
    resolve(&guard, "redis://[::ffff:127.0.0.1]:6379/")
        .await
        .unwrap();
    assert!(
        guard
            .seen()
            .iter()
            .all(|(_, address)| *address == IpAddr::from([127, 0, 0, 1]))
    );

    let error = resolve(&Addresses::allowing(), "redis://name.invalid:6379/")
        .await
        .unwrap_err();
    assert_eq!(error.kind(), HttpErrorKind::Transport);
}
