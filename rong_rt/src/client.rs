use bytes::Bytes;
use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use http::Request as HttpRequest;
use http::Uri;
use http::header;
use http_body_util::{BodyExt, combinators::BoxBody};
use hyper_http_proxy::ProxyConnector;
#[cfg(any(feature = "tls-aws-lc", feature = "tls-ring", test))]
use hyper_http_proxy::{Intercept, Proxy};
#[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::connect::dns::{GaiResolver, Name};
use std::io::Error;
use std::net::SocketAddr;
#[cfg(any(feature = "tls-aws-lc", feature = "tls-ring", test))]
use std::sync::Mutex;
use std::sync::{Arc, OnceLock, RwLock};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Duration, Instant, timeout};
use tower_service::Service;

use crate::http::{HttpError, HttpErrorKind, NetworkAccessGuard, check_address};
use crate::observer::Recorder;

pub const DEFAULT_BLOCKING_BODY_LIMIT: usize = 512 * 1024;
pub const DEFAULT_STREAM_COALESCE_TARGET: usize = 512 * 1024;
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// The error text when the request timeout elapses.
pub(crate) const REQUEST_TIMEOUT_ERROR: &str = "request timeout";
const MIN_STREAM_COALESCE_TARGET: usize = 4 * 1024;
const STREAM_CHAN_CAP: usize = 256;

fn body_frame_timeout(
    request_deadline: Option<Instant>,
    read_frame_timeout: Duration,
) -> Result<(Duration, bool), String> {
    let Some(deadline) = request_deadline else {
        return Ok((read_frame_timeout, false));
    };
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err("request timeout".to_string());
    }
    Ok((
        remaining.min(read_frame_timeout),
        remaining <= read_frame_timeout,
    ))
}

#[cfg(feature = "network-observer")]
type HttpClient = Client<
    RetryConnect<
        TimedTlsConnector<
            hyper_rustls::HttpsConnector<
                TimedTcpConnector<ProxyConnector<HttpConnector<GuardedResolver>>>,
            >,
        >,
    >,
    BoxBody<Bytes, Error>,
>;

#[cfg(not(feature = "network-observer"))]
type HttpClient = Client<
    RetryConnect<hyper_rustls::HttpsConnector<ProxyConnector<HttpConnector<GuardedResolver>>>>,
    BoxBody<Bytes, Error>,
>;

/// Waits before each further connect attempt after a reset.
const CONNECT_RETRY_DELAYS: [Duration; 2] =
    [Duration::from_millis(150), Duration::from_millis(400)];

/// Connects again when the peer or a middlebox resets or aborts the connection while it is
/// being opened (TCP or the TLS handshake). No request byte has been sent then, so this is
/// safe for every method. A refusal, a timeout or a certificate error is final. The
/// request's own timeout and abort still bound every attempt.
#[derive(Clone, Debug)]
struct RetryConnect<C> {
    inner: C,
}

impl<C> Service<Uri> for RetryConnect<C>
where
    C: Service<Uri> + Clone + Send + 'static,
    C::Response: Send + 'static,
    C::Error: Into<Box<dyn std::error::Error + Send + Sync>> + 'static,
    C::Future: Send + 'static,
{
    type Response = C::Response;
    type Error = Box<dyn std::error::Error + Send + Sync>;
    type Future = BoxFuture<'static, Result<Self::Response, Self::Error>>;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        let first = self.inner.call(uri.clone());
        // Each retry readies its own clone: `call` may only follow its own `poll_ready`.
        let mut inner = self.inner.clone();
        async move {
            let mut result: Result<C::Response, Self::Error> = first.await.map_err(Into::into);
            for delay in CONNECT_RETRY_DELAYS {
                match &result {
                    Err(error) if is_connection_reset(&**error) => {}
                    _ => break,
                }
                tokio::time::sleep(delay).await;
                if let Err(error) = futures::future::poll_fn(|cx| inner.poll_ready(cx)).await {
                    return Err(error.into());
                }
                result = inner.call(uri.clone()).await.map_err(Into::into);
            }
            result
        }
        .boxed()
    }
}

/// Whether `error` or one of its causes is a reset or aborted connection.
fn is_connection_reset(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(error);
    while let Some(error) = current {
        if let Some(io) = error.downcast_ref::<std::io::Error>()
            && matches!(
                io.kind(),
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
            )
        {
            return true;
        }
        current = error.source();
    }
    false
}

#[cfg(feature = "network-observer")]
fn connection_info<T: hyper_util::client::legacy::connect::Connection>(
    conn: &T,
) -> Option<hyper_util::client::legacy::connect::HttpInfo> {
    let mut exts = http::Extensions::new();
    conn.connected().get_extras(&mut exts);
    exts.remove()
}

/// Records TCP (+ optional HTTP proxy CONNECT) setup duration and remote peer address.
#[cfg(feature = "network-observer")]
#[derive(Clone, Debug)]
struct TimedTcpConnector<C> {
    inner: C,
}

#[cfg(feature = "network-observer")]
impl<C> Service<Uri> for TimedTcpConnector<C>
where
    C: Service<Uri> + Clone + Send + 'static,
    C::Response: hyper_util::client::legacy::connect::Connection + Send + 'static,
    C::Error: Into<Box<dyn std::error::Error + Send + Sync>> + 'static,
    C::Future: Send + 'static,
{
    type Response = C::Response;
    type Error = Box<dyn std::error::Error + Send + Sync>;
    type Future = BoxFuture<'static, Result<Self::Response, Self::Error>>;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        let timings = crate::observer::current_connect_timings();
        let started = Instant::now();
        let fut = self.inner.call(uri);
        async move {
            let conn = fut.await.map_err(Into::into)?;
            if let Some(timings) = timings {
                let remote_addr = connection_info(&conn).map(|info| info.remote_addr());
                timings.record_tcp(started.elapsed(), remote_addr);
            }
            Ok(conn)
        }
        .boxed()
    }
}

/// Records TLS handshake duration (for `https://`) and marks that a fresh connection was opened.
#[cfg(feature = "network-observer")]
#[derive(Clone, Debug)]
struct TimedTlsConnector<C> {
    inner: C,
}

#[cfg(feature = "network-observer")]
impl<C> Service<Uri> for TimedTlsConnector<C>
where
    C: Service<Uri> + Clone + Send + 'static,
    C::Response: hyper_util::client::legacy::connect::Connection + Send + 'static,
    C::Error: Into<Box<dyn std::error::Error + Send + Sync>> + 'static,
    C::Future: Send + 'static,
{
    type Response = C::Response;
    type Error = Box<dyn std::error::Error + Send + Sync>;
    type Future = BoxFuture<'static, Result<Self::Response, Self::Error>>;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        let timings = crate::observer::current_connect_timings();
        if let Some(timings) = &timings {
            timings.begin_attempt();
        }
        let is_https = uri.scheme_str() == Some("https");
        let started = Instant::now();
        let fut = self.inner.call(uri);
        async move {
            let conn = fut.await.map_err(Into::into)?;
            if let Some(timings) = timings {
                let info = connection_info(&conn);
                timings.record_connected(started.elapsed(), is_https, info.as_ref());
            }
            Ok(conn)
        }
        .boxed()
    }
}

/// Holds its guard: connecting runs on the executor, outside the caller's scope.
#[derive(Clone)]
struct GuardedResolver {
    inner: GaiResolver,
    guard: Option<Arc<dyn NetworkAccessGuard>>,
}

#[cfg(any(feature = "tls-aws-lc", feature = "tls-ring", test))]
impl GuardedResolver {
    fn new(guard: Option<Arc<dyn NetworkAccessGuard>>) -> Self {
        Self {
            inner: GaiResolver::new(),
            guard,
        }
    }
}

impl Service<Name> for GuardedResolver {
    type Response = std::vec::IntoIter<SocketAddr>;
    type Error = std::io::Error;
    type Future = BoxFuture<'static, Result<Self::Response, Self::Error>>;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, name: Name) -> Self::Future {
        let host = name.as_str().to_string();
        let guard = self.guard.clone();
        #[cfg(feature = "network-observer")]
        let timings = crate::observer::current_connect_timings();
        #[cfg(feature = "network-observer")]
        let started = Instant::now();
        let resolve = self.inner.call(name);
        async move {
            let addresses: Vec<_> = resolve.await?.collect();
            #[cfg(feature = "network-observer")]
            if let Some(timings) = timings {
                timings.record_dns(started.elapsed(), addresses.first().copied());
            }
            if let Some(guard) = guard {
                for address in &addresses {
                    check_address(guard.as_ref(), &host, address.ip()).map_err(|error| {
                        std::io::Error::new(std::io::ErrorKind::PermissionDenied, error)
                    })?;
                }
            }
            Ok(addresses.into_iter())
        }
        .boxed()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProxyConfig {
    uri: Uri,
}

#[derive(Clone)]
#[cfg(any(feature = "tls-aws-lc", feature = "tls-ring", test))]
struct CachedClient {
    proxy: Option<ProxyConfig>,
    client: HttpClient,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RequestTimeouts {
    pub request_timeout: Option<Duration>,
    pub connect_timeout: Option<Duration>,
    /// Bound only the wait for the response head: a streamed body may then stay
    /// open, and silent, for as long as the caller keeps it (SSE).
    pub unbounded_body: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct AbortSignal {
    future: Shared<BoxFuture<'static, ()>>,
}

impl AbortSignal {
    fn new(abort_rx: oneshot::Receiver<()>) -> Self {
        Self {
            future: abort_rx.map(|_| ()).boxed().shared(),
        }
    }

    async fn cancelled(&self) {
        self.future.clone().await;
    }
}

#[cfg(all(feature = "tls-aws-lc", feature = "tls-ring"))]
compile_error!("Enable only one TLS backend feature for rong_rt: `tls-aws-lc` or `tls-ring`.");

#[cfg(any(feature = "tls-aws-lc", feature = "tls-ring", test))]
static CLIENT: OnceLock<Mutex<Option<CachedClient>>> = OnceLock::new();
static PROXY_CONFIG: OnceLock<RwLock<Option<ProxyConfig>>> = OnceLock::new();
#[cfg(test)]
static TEST_GUARD: OnceLock<Mutex<()>> = OnceLock::new();

/// `error` and its causes: hyper's connect error alone does not say whether DNS, the
/// address guard or TLS refused.
fn chain(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

/// The guard's refusal of a resolved address, among the causes of a failed connect.
fn access_denied<'a>(error: &'a (dyn std::error::Error + 'static)) -> Option<&'a HttpError> {
    if let Some(error) = error.downcast_ref::<HttpError>() {
        return (error.kind() == HttpErrorKind::AccessDenied).then_some(error);
    }
    // An `io::Error`'s source skips the error it wraps.
    match error
        .downcast_ref::<std::io::Error>()
        .and_then(|error| error.get_ref())
    {
        Some(wrapped) => access_denied(wrapped),
        None => error.source().and_then(access_denied),
    }
}

fn fail(mut recorder: Recorder, error: String) -> HttpError {
    recorder.fail(&error);
    error.into()
}

async fn forward_or_buffer_chunk(
    tx: &mpsc::Sender<Result<Bytes, String>>,
    buf: &mut bytes::BytesMut,
    data: Bytes,
    coalesce_target: usize,
) -> bool {
    if coalesce_target == 0 || (buf.is_empty() && data.len() >= coalesce_target) {
        return tx.send(Ok(data)).await.is_ok();
    }

    buf.extend_from_slice(&data);
    if buf.len() >= coalesce_target {
        let out = buf.split().freeze();
        return tx.send(Ok(out)).await.is_ok();
    }

    true
}

#[cfg(any(feature = "tls-aws-lc", feature = "tls-ring", test))]
fn client_cache() -> &'static Mutex<Option<CachedClient>> {
    CLIENT.get_or_init(|| Mutex::new(None))
}

fn proxy_config_store() -> &'static RwLock<Option<ProxyConfig>> {
    PROXY_CONFIG.get_or_init(|| RwLock::new(None))
}

#[cfg(any(feature = "tls-aws-lc", feature = "tls-ring", test))]
fn invalidate_client_cache() {
    if let Ok(mut slot) = client_cache().lock() {
        *slot = None;
    }
}

#[cfg(not(any(feature = "tls-aws-lc", feature = "tls-ring", test)))]
fn invalidate_client_cache() {}

#[cfg(test)]
pub(crate) fn test_guard() -> std::sync::MutexGuard<'static, ()> {
    TEST_GUARD
        .get_or_init(|| Mutex::new(()))
        .lock()
        .expect("test guard lock")
}

fn current_proxy() -> Option<ProxyConfig> {
    proxy_config_store()
        .read()
        .ok()
        .and_then(|g| g.as_ref().cloned())
}

fn parse_proxy_uri(proxy_url: &str) -> Result<Uri, String> {
    let uri = proxy_url
        .parse::<Uri>()
        .map_err(|e| format!("invalid proxy URL: {}", e))?;

    if uri.scheme_str() != Some("http") {
        return Err("unsupported proxy URL scheme (only http:// is supported)".to_string());
    }

    uri.authority()
        .ok_or_else(|| "proxy URL must include host[:port]".to_string())?;

    if uri.host().is_none() {
        return Err("proxy URL must include host".to_string());
    }

    Ok(uri)
}

/// Configure global HTTP proxy (no auth, no env fallback).
/// Supported formats:
/// - `http://host:port`
/// - `http://username:password@host:port` (Basic proxy auth)
pub fn set_proxy(proxy_url: &str) -> Result<(), String> {
    let uri = parse_proxy_uri(proxy_url)?;
    {
        let mut proxy = proxy_config_store()
            .write()
            .map_err(|_| "proxy config lock poisoned".to_string())?;
        *proxy = Some(ProxyConfig { uri });
    }
    invalidate_client_cache();
    Ok(())
}

/// Clear global proxy configuration.
pub fn clear_proxy() {
    if let Ok(mut proxy) = proxy_config_store().write() {
        *proxy = None;
    }
    invalidate_client_cache();
}

/// Read current proxy URL.
pub fn get_proxy() -> Option<String> {
    current_proxy().map(|p| p.uri.to_string())
}

#[cfg(feature = "tls-aws-lc")]
fn tls_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::aws_lc_rs::default_provider()
}

#[cfg(feature = "tls-ring")]
fn tls_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

#[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
fn build_client(
    proxy: Option<ProxyConfig>,
    connect_timeout: Option<Duration>,
    guard: Option<Arc<dyn NetworkAccessGuard>>,
) -> HttpClient {
    let provider = tls_provider();

    let _ = provider.clone().install_default();

    let mut connector = HttpConnector::new_with_resolver(GuardedResolver::new(guard));
    // Required when using wrap_connector and https URIs.
    connector.enforce_http(false);
    connector.set_connect_timeout(connect_timeout);

    let mut proxy_connector = ProxyConnector::unsecured(connector);
    if let Some(proxy_config) = proxy {
        let mut proxy = build_proxy(proxy_config);
        // Use CONNECT for both HTTP/HTTPS to keep request path handling simple.
        proxy.force_connect();
        proxy_connector.add_proxy(proxy);
    }

    #[cfg(feature = "network-observer")]
    let https = TimedTlsConnector {
        inner: HttpsConnectorBuilder::new()
            .with_provider_and_webpki_roots(provider)
            .expect("failed to configure TLS root store")
            .https_or_http()
            .enable_http1()
            .wrap_connector(TimedTcpConnector {
                inner: proxy_connector,
            }),
    };

    #[cfg(not(feature = "network-observer"))]
    let https = HttpsConnectorBuilder::new()
        .with_provider_and_webpki_roots(provider)
        .expect("failed to configure TLS root store")
        .https_or_http()
        .enable_http1()
        .wrap_connector(proxy_connector);

    Client::builder(hyper_util::rt::TokioExecutor::new()).build(RetryConnect { inner: https })
}

#[cfg(any(feature = "tls-aws-lc", feature = "tls-ring", test))]
fn build_proxy(proxy_config: ProxyConfig) -> Proxy {
    Proxy::new(Intercept::All, proxy_config.uri)
}

#[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
fn client(timeouts: RequestTimeouts) -> Result<HttpClient, String> {
    let connect_timeout = timeouts.connect_timeout;

    // A guarded request gets a fresh pool so it cannot reuse a connection
    // established outside the guard, and bypasses proxies whose resolver and
    // destination connection are outside this process's address policy.
    if let Some(guard) = crate::http::current_network_access_guard() {
        return Ok(build_client(None, connect_timeout, Some(guard)));
    }
    let proxy = current_proxy();

    if let Ok(slot) = client_cache().lock()
        && let Some(cached) = slot.as_ref()
        && cached.proxy == proxy
        && connect_timeout.is_none()
    {
        return Ok(cached.client.clone());
    }

    let built = build_client(proxy.clone(), connect_timeout, None);
    if connect_timeout.is_some() {
        return Ok(built);
    }

    let mut slot = client_cache()
        .lock()
        .map_err(|_| "client cache lock poisoned".to_string())?;
    *slot = Some(CachedClient {
        proxy,
        client: built.clone(),
    });
    Ok(built)
}

#[cfg(not(any(feature = "tls-aws-lc", feature = "tls-ring")))]
fn client(_timeouts: RequestTimeouts) -> Result<HttpClient, String> {
    Err(
        "rong_rt requires an explicit TLS backend. Enable exactly one of `tls-aws-lc` or `tls-ring` from your top-level crate."
            .to_string(),
    )
}

pub struct HttpResponse {
    pub status: http::StatusCode,
    pub headers: http::HeaderMap,
    pub body: HttpBody,
}

pub enum HttpBody {
    Empty,
    Small(Bytes),
    Stream(mpsc::Receiver<Result<Bytes, String>>),
}

pub(crate) fn shared_abort_signal(abort_rx: Option<oneshot::Receiver<()>>) -> Option<AbortSignal> {
    abort_rx.map(AbortSignal::new)
}

pub async fn send_request_with_timeout(
    request: HttpRequest<BoxBody<Bytes, Error>>,
    small_threshold: usize,
    abort_rx: Option<oneshot::Receiver<()>>,
    timeouts: RequestTimeouts,
) -> Result<HttpResponse, HttpError> {
    send_request_with_shared_abort(
        request,
        small_threshold,
        shared_abort_signal(abort_rx),
        DEFAULT_STREAM_COALESCE_TARGET,
        timeouts,
    )
    .await
}

pub async fn send_request_with_coalesce(
    request: HttpRequest<BoxBody<Bytes, Error>>,
    small_threshold: usize,
    abort_rx: Option<oneshot::Receiver<()>>,
    stream_coalesce_target: usize,
    timeouts: RequestTimeouts,
) -> Result<HttpResponse, HttpError> {
    send_request_with_shared_abort(
        request,
        small_threshold,
        shared_abort_signal(abort_rx),
        stream_coalesce_target,
        timeouts,
    )
    .await
}

pub(crate) async fn send_request_with_shared_abort(
    mut request: HttpRequest<BoxBody<Bytes, Error>>,
    small_threshold: usize,
    abort_signal: Option<AbortSignal>,
    stream_coalesce_target: usize,
    timeouts: RequestTimeouts,
) -> Result<HttpResponse, HttpError> {
    let client = client(timeouts)?;
    let recorder = Recorder::start(&mut request);
    let join = crate::RongExecutor::global().spawn(async move {
        process_request(
            client,
            request,
            small_threshold,
            stream_coalesce_target,
            abort_signal,
            timeouts,
            recorder,
        )
        .await
    });

    join.await
        .map_err(|e| format!("user task panicked or runtime dropped: {}", e))?
}

async fn process_request(
    client: HttpClient,
    req: HttpRequest<BoxBody<Bytes, Error>>,
    small: usize,
    stream_coalesce_target: usize,
    abort_signal: Option<AbortSignal>,
    timeouts: RequestTimeouts,
    mut recorder: Recorder,
) -> Result<HttpResponse, HttpError> {
    let request_timeout = timeouts.request_timeout.unwrap_or(DEFAULT_REQUEST_TIMEOUT);
    let unbounded_body = timeouts.unbounded_body;
    const READ_FRAME_TIMEOUT: Duration = Duration::from_secs(120);
    let request_deadline = Instant::now().checked_add(request_timeout);

    let req_fut = recorder.scope_connect(client.request(req));
    let sent = if let Some(signal) = abort_signal.as_ref() {
        tokio::select! {
            res = timeout(request_timeout, req_fut) => Some(res),
            _ = signal.cancelled() => None,
        }
    } else {
        Some(timeout(request_timeout, req_fut).await)
    };
    let resp = match sent {
        Some(Ok(Ok(r))) => r,
        Some(Ok(Err(e))) => {
            let Some(denied) = access_denied(&e) else {
                return Err(fail(recorder, format!("request failed: {}", chain(&e))));
            };
            recorder.block(denied.message());
            return Err(denied.clone());
        }
        Some(Err(_)) => return Err(fail(recorder, REQUEST_TIMEOUT_ERROR.to_string())),
        None => {
            recorder.abort();
            return Err("aborted".to_string().into());
        }
    };
    let (parts, mut body) = resp.into_parts();
    recorder.response_head(&parts);

    let cl = parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);

    if cl > 0 && cl <= small {
        let mut buf = Vec::with_capacity(cl);
        loop {
            let (frame_timeout, request_limited) =
                match body_frame_timeout(request_deadline, READ_FRAME_TIMEOUT) {
                    Ok(timeout) => timeout,
                    Err(err) => return Err(fail(recorder, err)),
                };
            let read = if let Some(signal) = abort_signal.as_ref() {
                tokio::select! {
                    maybe = timeout(frame_timeout, body.frame()) => Some(maybe),
                    _ = signal.cancelled() => None,
                }
            } else {
                Some(timeout(frame_timeout, body.frame()).await)
            };
            match read {
                Some(Ok(Some(Ok(frame)))) => {
                    if let Some(data) = frame.data_ref() {
                        recorder.chunk(data);
                        buf.extend_from_slice(data);
                    }
                    if buf.len() > small {
                        return Err(fail(recorder, "body exceeded small threshold".to_string()));
                    }
                }
                Some(Ok(Some(Err(e)))) => {
                    return Err(fail(recorder, format!("read frame: {}", e)));
                }
                Some(Ok(None)) => break,
                Some(Err(_)) if request_limited => {
                    return Err(fail(recorder, "request timeout".to_string()));
                }
                Some(Err(_)) => return Err(fail(recorder, "read timeout".to_string())),
                None => {
                    recorder.abort();
                    return Err("aborted".to_string().into());
                }
            }
        }
        recorder.complete();
        return Ok(HttpResponse {
            status: parts.status,
            headers: parts.headers,
            body: HttpBody::Small(Bytes::from(buf)),
        });
    }

    let (tx, rx) = mpsc::channel::<Result<Bytes, String>>(STREAM_CHAN_CAP);
    let abort_signal = abort_signal.clone();
    // `0` disables response-body coalescing and forwards frames as they arrive.
    let coalesce_target = if stream_coalesce_target == 0 {
        0
    } else {
        stream_coalesce_target.max(MIN_STREAM_COALESCE_TARGET)
    };
    let tx_monitor = tx.clone();
    let stream_task = tokio::task::spawn(async move {
        let mut body = body;
        let mut buf: bytes::BytesMut = if coalesce_target == 0 {
            bytes::BytesMut::new()
        } else {
            bytes::BytesMut::with_capacity(coalesce_target)
        };
        let mut aborted = false;
        let mut error = None;
        let mut dropped = false;
        loop {
            let read = if unbounded_body {
                if let Some(signal) = abort_signal.as_ref() {
                    tokio::select! {
                        maybe = body.frame() => Some(Ok::<_, tokio::time::error::Elapsed>(maybe)),
                        _ = signal.cancelled() => None,
                    }
                } else {
                    Some(Ok::<_, tokio::time::error::Elapsed>(body.frame().await))
                }
            } else {
                let (frame_timeout, request_limited) =
                    match body_frame_timeout(request_deadline, READ_FRAME_TIMEOUT) {
                        Ok(timeout) => timeout,
                        Err(err) => {
                            error = Some(err);
                            break;
                        }
                    };
                let read = if let Some(signal) = abort_signal.as_ref() {
                    tokio::select! {
                        maybe = timeout(frame_timeout, body.frame()) => Some(maybe),
                        _ = signal.cancelled() => None,
                    }
                } else {
                    Some(timeout(frame_timeout, body.frame()).await)
                };
                if request_limited && matches!(read, Some(Err(_))) {
                    error = Some(REQUEST_TIMEOUT_ERROR.to_string());
                    break;
                }
                read
            };
            match read {
                Some(Ok(Some(Ok(frame)))) => {
                    if let Ok(data) = frame.into_data() {
                        recorder.chunk(&data);
                        if !forward_or_buffer_chunk(&tx, &mut buf, data, coalesce_target).await {
                            dropped = true;
                            break;
                        }
                    }
                }
                Some(Ok(Some(Err(e)))) => {
                    error = Some(format!("read frame: {}", e));
                    break;
                }
                Some(Ok(None)) => break,
                Some(Err(_)) => {
                    error = Some("read timeout".to_string());
                    break;
                }
                None => {
                    aborted = true;
                    break;
                }
            }
        }
        if aborted {
            recorder.abort();
            let _ = tx.send(Err("aborted".to_string())).await;
            return;
        }
        let failed = error.is_some();
        if let Some(err) = error {
            recorder.fail(&err);
            let _ = tx.send(Err(err)).await;
        }
        if !buf.is_empty() {
            let out = buf.split().freeze();
            dropped |= tx.send(Ok(out)).await.is_err();
        }
        if !failed && !dropped {
            recorder.complete();
        }
    });
    tokio::task::spawn(async move {
        if let Err(join_err) = stream_task.await {
            if join_err.is_panic() {
                let _ = tx_monitor
                    .send(Err("stream task panicked".to_string()))
                    .await;
            } else if join_err.is_cancelled() {
                let _ = tx_monitor
                    .send(Err("stream task cancelled".to_string()))
                    .await;
            }
        }
    });

    Ok(HttpResponse {
        status: parts.status,
        headers: parts.headers,
        body: HttpBody::Stream(rx),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::IpAddr;

    struct RejectLoopback;

    impl crate::http::NetworkAccessGuard for RejectLoopback {
        fn check_access(&self, _uri: &http::Uri) -> Result<(), crate::http::HttpError> {
            Ok(())
        }

        fn check_resolved_address(
            &self,
            _host: &str,
            address: IpAddr,
        ) -> Result<(), crate::http::HttpError> {
            if address.is_loopback() {
                Err(crate::http::HttpError::access_denied("loopback blocked"))
            } else {
                Ok(())
            }
        }
    }

    /// Fails each connect with `failures` in turn, then connects.
    #[derive(Clone)]
    struct FlakyConnect {
        attempts: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        failures: std::sync::Arc<Vec<std::io::ErrorKind>>,
    }

    impl Service<Uri> for FlakyConnect {
        type Response = ();
        type Error = std::io::Error;
        type Future = BoxFuture<'static, Result<(), std::io::Error>>;

        fn poll_ready(
            &mut self,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn call(&mut self, _uri: Uri) -> Self::Future {
            let attempt = self
                .attempts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let failure = self.failures.get(attempt).copied();
            async move {
                match failure {
                    Some(kind) => Err(std::io::Error::new(kind, "connect failed")),
                    None => Ok(()),
                }
            }
            .boxed()
        }
    }

    async fn connect_through(failures: Vec<std::io::ErrorKind>) -> (bool, usize) {
        let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut connector = RetryConnect {
            inner: FlakyConnect {
                attempts: attempts.clone(),
                failures: std::sync::Arc::new(failures),
            },
        };
        let connected = connector
            .call("https://example.com".parse().unwrap())
            .await
            .is_ok();
        (
            connected,
            attempts.load(std::sync::atomic::Ordering::SeqCst),
        )
    }

    #[tokio::test]
    async fn a_reset_while_connecting_connects_again() {
        use std::io::ErrorKind::{ConnectionAborted, ConnectionReset};
        assert_eq!(connect_through(vec![ConnectionReset]).await, (true, 2));
        assert_eq!(
            connect_through(vec![ConnectionReset, ConnectionAborted]).await,
            (true, 3)
        );
        // Two retries, then the reset is the answer.
        assert_eq!(connect_through(vec![ConnectionReset; 3]).await, (false, 3));
    }

    #[tokio::test]
    async fn other_connect_failures_are_final() {
        use std::io::ErrorKind::{ConnectionRefused, PermissionDenied, TimedOut};
        for kind in [ConnectionRefused, TimedOut, PermissionDenied] {
            assert_eq!(connect_through(vec![kind]).await, (false, 1), "{kind:?}");
        }
    }

    #[test]
    fn a_reset_is_found_among_the_causes() {
        #[derive(Debug)]
        struct Wrapper(std::io::Error);
        impl std::fmt::Display for Wrapper {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("client error (Connect)")
            }
        }
        impl std::error::Error for Wrapper {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }
        let reset = Wrapper(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
        assert!(is_connection_reset(&reset));
        let refused = Wrapper(std::io::Error::from(std::io::ErrorKind::ConnectionRefused));
        assert!(!is_connection_reset(&refused));
    }

    #[tokio::test]
    async fn guarded_resolver_checks_addresses_used_for_connect() {
        let mut resolver = GuardedResolver::new(Some(Arc::new(RejectLoopback)));
        let error = resolver
            .call("localhost".parse().unwrap())
            .await
            .expect_err("loopback resolution must be blocked");
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("loopback blocked"));

        let mut resolver = GuardedResolver::new(None);
        let addresses = resolver.call("localhost".parse().unwrap()).await;
        assert!(addresses.expect("unguarded").next().is_some());
    }

    #[test]
    fn a_refusal_is_found_however_the_connectors_wrap_it() {
        use std::io::{Error, ErrorKind};
        let denied = || Error::new(ErrorKind::PermissionDenied, HttpError::access_denied("no"));
        for error in [denied(), Error::other(denied())] {
            assert_eq!(access_denied(&error).expect("refusal").message(), "no");
        }
        // The system's own refusal, and a transport failure, are not the guard's.
        for error in [
            Error::from(ErrorKind::PermissionDenied),
            Error::other(HttpError::from("broken".to_string())),
        ] {
            assert!(access_denied(&error).is_none());
        }
    }

    #[test]
    fn custom_connect_timeout_does_not_populate_shared_cache() {
        let _guard = test_guard();
        invalidate_client_cache();
        clear_proxy();

        let _ = client(RequestTimeouts {
            connect_timeout: Some(Duration::from_secs(1)),
            ..Default::default()
        })
        .expect("custom-timeout client");
        assert!(client_cache().lock().expect("cache lock").is_none());

        let _ = client(RequestTimeouts::default()).expect("default client");
        assert!(client_cache().lock().expect("cache lock").is_some());
    }

    #[test]
    fn custom_connect_timeout_keeps_shared_cache_intact() {
        let _guard = test_guard();
        invalidate_client_cache();
        clear_proxy();

        let _ = client(RequestTimeouts::default()).expect("default client");
        let had_cached_client_before = client_cache()
            .lock()
            .expect("cache lock")
            .as_ref()
            .is_some();

        let _ = client(RequestTimeouts {
            connect_timeout: Some(Duration::from_secs(1)),
            ..Default::default()
        })
        .expect("custom-timeout client");

        let had_cached_client_after = client_cache()
            .lock()
            .expect("cache lock")
            .as_ref()
            .is_some();

        assert!(had_cached_client_before);
        assert!(had_cached_client_after);
    }

    #[test]
    fn proxy_url_supports_basic_auth() {
        let _guard = test_guard();
        let uri = parse_proxy_uri("http://bob:secret@127.0.0.1:8080").expect("valid proxy uri");
        let proxy = build_proxy(ProxyConfig { uri });
        let auth = proxy
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let proxy_auth = proxy
            .headers()
            .get("proxy-authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");

        assert_eq!(auth, "Basic Ym9iOnNlY3JldA==");
        assert_eq!(proxy_auth, "Basic Ym9iOnNlY3JldA==");
    }

    #[test]
    fn proxy_url_without_auth_has_no_auth_headers() {
        let _guard = test_guard();
        let uri = parse_proxy_uri("http://127.0.0.1:8080").expect("valid proxy uri");
        let proxy = build_proxy(ProxyConfig { uri });
        assert!(proxy.headers().get("authorization").is_none());
        assert!(proxy.headers().get("proxy-authorization").is_none());
    }

    #[test]
    fn proxy_only_supports_http_scheme() {
        let _guard = test_guard();
        let err = parse_proxy_uri("https://127.0.0.1:8080").expect_err("must reject https");
        assert!(err.contains("only http:// is supported"));
    }
}
