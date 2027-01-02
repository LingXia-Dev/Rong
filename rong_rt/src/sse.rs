use bytes::Bytes;
use http::Request as HttpRequest;
use http::header;
use http::{HeaderValue, header::HeaderName};
use http_body_util::{BodyExt, Full, combinators::BoxBody};
use std::cmp;
use std::fmt;
use std::io::Error;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio_stream::wrappers::ReceiverStream;

use crate::client::{self, HttpBody, HttpResponse, RequestTimeouts};
use crate::http::HttpErrorKind;
use crate::observer::{HopId, NetworkRequestKind, OwnerCapture, tag_request};

// SSE is latency-sensitive; forward frames immediately instead of waiting for body coalescing.
const SSE_STREAM_COALESCE_TARGET: usize = 0;
const SSE_EVENT_CHAN_CAP: usize = 128;

/// The most response body kept on an [`SseError`] for a refused response.
pub const SSE_ERROR_BODY_LIMIT: usize = 64 * 1024;
/// How long a refused response's body is read before giving up on the rest.
const SSE_ERROR_BODY_READ_TIMEOUT: Duration = Duration::from_secs(5);

type SseConnectionPartsWithOpen = (
    mpsc::Receiver<Result<SseEvent, SseError>>,
    Option<oneshot::Sender<()>>,
    oneshot::Receiver<Result<String, SseError>>,
);

/// Why an SSE connection failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SseErrorKind {
    /// The request could not be built (bad method, header or URL).
    InvalidRequest,
    /// The network access guard refused the request. Retried only when a name that had led to
    /// an open stream resolves to a refused address.
    AccessDenied,
    /// The server answered with a status other than 2xx. Never retried.
    HttpStatus,
    /// A 2xx answer that is not `text/event-stream`. Never retried.
    ContentType,
    /// Connecting or sending the request failed.
    ConnectionFailed,
    /// No response head arrived within the request timeout.
    RequestTimeout,
    /// An open stream failed while it was read.
    StreamFailed,
    /// An open stream sent no bytes within the idle timeout.
    IdleTimeout,
}

impl SseErrorKind {
    /// A stable snake_case name for the kind.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::AccessDenied => "access_denied",
            Self::HttpStatus => "http_status",
            Self::ContentType => "content_type",
            Self::ConnectionFailed => "connection_failed",
            Self::RequestTimeout => "request_timeout",
            Self::StreamFailed => "stream_failed",
            Self::IdleTimeout => "idle_timeout",
        }
    }
}

/// The response the server refused the stream with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseErrorResponse {
    pub status: u16,
    pub status_text: String,
    /// Header names in lowercase, in the order received.
    pub headers: Vec<(String, String)>,
    /// The body as text, at most [`SSE_ERROR_BODY_LIMIT`] bytes of it.
    pub body: String,
    pub body_truncated: bool,
}

/// A failed SSE connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseError {
    pub kind: SseErrorKind,
    pub message: String,
    /// Set for [`SseErrorKind::HttpStatus`] and [`SseErrorKind::ContentType`].
    pub response: Option<SseErrorResponse>,
}

impl SseError {
    pub fn new(kind: SseErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            response: None,
        }
    }
}

impl fmt::Display for SseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SseError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SseScheme {
    Http,
    Https,
}

impl SseScheme {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }
}

/// Parsed destination for an SSE connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseDestination {
    pub scheme: SseScheme,
    pub target: String,
    pub path: String,
    pub query: Option<String>,
}

impl SseDestination {
    pub fn to_url(&self) -> Result<String, String> {
        let target = self.target.trim();
        if target.is_empty() {
            return Err("destination.target cannot be empty".to_string());
        }

        let mut path = self.path.trim().to_string();
        if path.is_empty() {
            path = "/".to_string();
        } else if !path.starts_with('/') {
            path = format!("/{}", path);
        }

        let mut url = format!("{}://{}{}", self.scheme.as_str(), target, path);
        if let Some(query) = &self.query {
            let q = query.trim_start_matches('?');
            if !q.is_empty() {
                url.push('?');
                url.push_str(q);
            }
        }
        Ok(url)
    }
}

/// Reconnect behavior for SSE connections.
///
/// Only a failed connection, a dropped (or cleanly closed) stream and, once a
/// stream has opened, a refused address are retried; a refused response never
/// is. The first delay is `base_delay` (or the
/// server's last `retry:` value), doubling up to `max_delay`; the retry count
/// resets once a stream opens. Defaults: enabled, 1000 ms base, 30000 ms max,
/// unlimited retries.
#[derive(Clone, Debug)]
pub struct SseReconnectOptions {
    pub enabled: bool,
    pub max_retries: Option<u32>,
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for SseReconnectOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            max_retries: None,
            base_delay: Duration::from_millis(1000),
            max_delay: Duration::from_millis(30_000),
        }
    }
}

/// Connection options for a new SSE session.
#[derive(Clone, Debug)]
pub struct SseConnectOptions {
    destination: SseDestination,
    method: String,
    body: Option<Bytes>,
    headers: Vec<(String, String)>,
    last_event_id: Option<String>,
    reconnect: SseReconnectOptions,
    request_timeout: Option<Duration>,
    connect_timeout: Option<Duration>,
    idle_timeout: Option<Duration>,
}

impl SseConnectOptions {
    /// Build SSE options from a full `http://` or `https://` URL.
    pub fn new(url: impl AsRef<str>) -> Result<Self, String> {
        let destination = parse_destination(url.as_ref())?;
        Ok(Self {
            destination,
            method: "GET".to_string(),
            body: None,
            headers: Vec::new(),
            last_event_id: None,
            reconnect: SseReconnectOptions::default(),
            request_timeout: None,
            connect_timeout: None,
            idle_timeout: None,
        })
    }

    /// Set the request method (any HTTP token; default `GET`).
    pub fn with_method(mut self, method: impl Into<String>) -> Self {
        self.method = method.into();
        self
    }

    /// Set the request body, sent again on every reconnect.
    pub fn with_body(mut self, body: impl Into<Bytes>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// Add a request header. A caller header replaces the default of the same
    /// name (`Accept`, `Cache-Control`, `User-Agent`).
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Set the initial `Last-Event-ID` header.
    pub fn with_last_event_id(mut self, last_event_id: impl Into<String>) -> Self {
        self.last_event_id = Some(last_event_id.into());
        self
    }

    /// Override the reconnect policy for this connection.
    pub fn with_reconnect(mut self, reconnect: SseReconnectOptions) -> Self {
        self.reconnect = reconnect;
        self
    }

    /// Bound the wait for the response head (default 60 s). The open stream
    /// itself is not bounded; see [`Self::with_idle_timeout`].
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = Some(timeout);
        self
    }

    /// Override the socket-connect timeout used for the SSE handshake.
    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = Some(timeout);
        self
    }

    /// Treat an open stream that sends no bytes (comments included) for this
    /// long as dropped. Unset, a silent stream is kept open indefinitely.
    pub fn with_idle_timeout(mut self, timeout: Duration) -> Self {
        self.idle_timeout = Some(timeout);
        self
    }

    fn timeouts(&self) -> RequestTimeouts {
        RequestTimeouts {
            request_timeout: self.request_timeout,
            connect_timeout: self.connect_timeout,
            unbounded_body: true,
        }
    }
}

/// One parsed SSE event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SseEvent {
    pub event: String,
    pub data: String,
    pub id: Option<String>,
    pub retry_ms: Option<u64>,
    pub origin: String,
}

/// Active SSE connection with an event receiver and lifecycle controls.
pub struct SseConnection {
    pub events: mpsc::Receiver<Result<SseEvent, SseError>>,
    close_tx: Option<oneshot::Sender<()>>,
    opened_rx: Option<oneshot::Receiver<Result<String, SseError>>>,
}

impl SseConnection {
    /// Wait for the initial handshake result and return the connection origin.
    pub async fn opened(&mut self) -> Result<String, SseError> {
        match self.opened_rx.take() {
            Some(rx) => rx.await.map_err(|_| {
                SseError::new(SseErrorKind::ConnectionFailed, "sse open channel dropped")
            })?,
            None => Err(SseError::new(
                SseErrorKind::InvalidRequest,
                "sse open state already consumed",
            )),
        }
    }

    pub fn close(&mut self) {
        if let Some(tx) = self.close_tx.take() {
            let _ = tx.send(());
        }
    }

    pub fn into_parts(
        mut self,
    ) -> (
        mpsc::Receiver<Result<SseEvent, SseError>>,
        Option<oneshot::Sender<()>>,
    ) {
        let (_dummy_tx, dummy_rx) = mpsc::channel(1);
        let events = std::mem::replace(&mut self.events, dummy_rx);
        (events, self.close_tx.take())
    }

    pub fn into_parts_with_open(mut self) -> SseConnectionPartsWithOpen {
        let (_dummy_tx, dummy_rx) = mpsc::channel(1);
        let events = std::mem::replace(&mut self.events, dummy_rx);
        let (_dummy_open_tx, dummy_open_rx) = oneshot::channel();
        let opened_rx = self.opened_rx.take().unwrap_or(dummy_open_rx);
        (events, self.close_tx.take(), opened_rx)
    }

    pub fn into_event_stream(self) -> SseEventStream {
        let (events, close_tx, _opened_rx) = self.into_parts_with_open();
        SseEventStream {
            inner: ReceiverStream::new(events),
            close_tx,
        }
    }

    pub fn into_stream(self) -> SseEventStream {
        self.into_event_stream()
    }
}

impl Drop for SseConnection {
    fn drop(&mut self) {
        self.close();
    }
}

pub struct SseEventStream {
    inner: ReceiverStream<Result<SseEvent, SseError>>,
    close_tx: Option<oneshot::Sender<()>>,
}

impl SseEventStream {
    pub fn close(&mut self) {
        if let Some(tx) = self.close_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for SseEventStream {
    fn drop(&mut self) {
        self.close();
    }
}

impl tokio_stream::Stream for SseEventStream {
    type Item = Result<SseEvent, SseError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Pin::new(&mut self.inner).poll_next(cx)
    }
}

#[derive(Default)]
struct PendingEvent {
    event: Option<String>,
    data_lines: Vec<String>,
    id: Option<String>,
    retry_ms: Option<u64>,
}

/// Retry bookkeeping across the attempts of one connection.
struct RetryState {
    enabled: bool,
    max_retries: Option<u32>,
    base_delay_ms: u64,
    max_delay_ms: u64,
    retries: u32,
    next_delay_ms: u64,
    /// The server's last `retry:` value, clamped; it outlives the stream it came on.
    server_delay_ms: Option<u64>,
}

impl RetryState {
    fn new(reconnect: &SseReconnectOptions) -> Self {
        let base_delay_ms = cmp::max(1, reconnect.base_delay.as_millis() as u64);
        let max_delay_ms = cmp::max(base_delay_ms, reconnect.max_delay.as_millis() as u64);
        Self {
            enabled: reconnect.enabled,
            max_retries: reconnect.max_retries,
            base_delay_ms,
            max_delay_ms,
            retries: 0,
            next_delay_ms: base_delay_ms,
            server_delay_ms: None,
        }
    }

    fn opened(&mut self) {
        self.retries = 0;
        self.next_delay_ms = self.server_delay_ms.unwrap_or(self.base_delay_ms);
    }

    fn server_retry(&mut self, retry_ms: u64) {
        let delay = retry_ms.clamp(1, self.max_delay_ms);
        self.server_delay_ms = Some(delay);
        self.next_delay_ms = delay;
    }

    /// The delay before the next attempt, or `None` when no attempt is left.
    fn next_delay(&mut self) -> Option<u64> {
        if !self.enabled {
            return None;
        }
        if let Some(max_retries) = self.max_retries
            && self.retries >= max_retries
        {
            return None;
        }
        self.retries = self.retries.saturating_add(1);
        let delay = self.next_delay_ms.min(self.max_delay_ms);
        self.next_delay_ms = cmp::min(delay.saturating_mul(2), self.max_delay_ms);
        Some(delay)
    }
}

/// How an open stream ended.
enum StreamEnd {
    Closed,
    Failed(String),
    Idle(Duration),
}

/// Establish a new SSE connection from explicit options.
pub fn connect_sse(
    options: SseConnectOptions,
    abort_rx: Option<oneshot::Receiver<()>>,
) -> Result<SseConnection, String> {
    let (events_tx, events_rx) = mpsc::channel::<Result<SseEvent, SseError>>(SSE_EVENT_CHAN_CAP);
    let (close_tx, close_rx) = oneshot::channel::<()>();
    let (opened_tx, opened_rx) = oneshot::channel::<Result<String, SseError>>();
    let network_access_guard = crate::http::current_network_access_guard();
    let owner = OwnerCapture::capture();

    crate::RongExecutor::global().spawn(async move {
        owner
            .scope(crate::http::scope_network_access_guard_opt(
                network_access_guard,
                run_sse_worker(options, abort_rx, close_rx, events_tx, Some(opened_tx)),
            ))
            .await;
    });

    Ok(SseConnection {
        events: events_rx,
        close_tx: Some(close_tx),
        opened_rx: Some(opened_rx),
    })
}

/// Establish a new SSE connection from a URL string.
pub fn connect(
    url: impl AsRef<str>,
    abort_rx: Option<oneshot::Receiver<()>>,
) -> Result<SseConnection, String> {
    connect_sse(SseConnectOptions::new(url)?, abort_rx)
}

async fn run_sse_worker(
    options: SseConnectOptions,
    abort_rx: Option<oneshot::Receiver<()>>,
    close_rx: oneshot::Receiver<()>,
    events_tx: mpsc::Sender<Result<SseEvent, SseError>>,
    mut opened_tx: Option<oneshot::Sender<Result<String, SseError>>>,
) {
    let (stop_tx, mut stop_rx) = mpsc::unbounded_channel::<()>();

    let stop_tx_close = stop_tx.clone();
    tokio::task::spawn(async move {
        let _ = close_rx.await;
        let _ = stop_tx_close.send(());
    });

    if let Some(abort_rx) = abort_rx {
        let stop_tx_abort = stop_tx.clone();
        tokio::task::spawn(async move {
            let _ = abort_rx.await;
            let _ = stop_tx_abort.send(());
        });
    }

    let origin = format!(
        "{}://{}",
        options.destination.scheme.as_str(),
        options.destination.target
    );
    let mut retry = RetryState::new(&options.reconnect);
    let mut last_event_id = options.last_event_id.clone();

    loop {
        let mut req = match build_sse_request(&options, last_event_id.as_deref()) {
            Ok(v) => v,
            Err(e) => {
                let err = SseError::new(SseErrorKind::InvalidRequest, e);
                fail(&mut opened_tx, &events_tx, err).await;
                return;
            }
        };
        tag_request(&mut req, NetworkRequestKind::Sse, HopId::FIRST);
        if let Err(err) = crate::http::check_current_network_access(&req) {
            let err = SseError::new(
                SseErrorKind::AccessDenied,
                format!("sse request failed: {}", err),
            );
            fail(&mut opened_tx, &events_tx, err).await;
            return;
        }

        // Dropping this sender aborts the attempt, so it lives until the attempt ends.
        let (attempt_abort_tx, attempt_abort_rx) = oneshot::channel::<()>();
        let send_fut = client::send_request_with_coalesce(
            req,
            0,
            Some(attempt_abort_rx),
            SSE_STREAM_COALESCE_TARGET,
            options.timeouts(),
        );
        tokio::pin!(send_fut);

        let sent = tokio::select! {
            _ = stop_rx.recv() => {
                let _ = attempt_abort_tx.send(());
                return;
            }
            res = &mut send_fut => res,
        };
        let response = match sent {
            Ok(response) => response,
            Err(e) => {
                // The URL was judged above, so this refuses an address. A name that led to an
                // open stream may resolve badly for a while: that is retried.
                let denied = e.kind() == HttpErrorKind::AccessDenied;
                let err = if denied {
                    SseError::new(
                        SseErrorKind::AccessDenied,
                        format!("sse request failed: {}", e),
                    )
                } else if e.message() == client::REQUEST_TIMEOUT_ERROR {
                    let timeout = options
                        .request_timeout
                        .unwrap_or(client::DEFAULT_REQUEST_TIMEOUT);
                    SseError::new(
                        SseErrorKind::RequestTimeout,
                        format!(
                            "sse request timed out after {} ms waiting for the response",
                            timeout.as_millis()
                        ),
                    )
                } else {
                    SseError::new(
                        SseErrorKind::ConnectionFailed,
                        format!("sse request failed: {}", e),
                    )
                };
                let never_opened = opened_tx.is_some();
                if denied && never_opened {
                    fail(&mut opened_tx, &events_tx, err).await;
                    return;
                }
                match retry.next_delay() {
                    Some(delay_ms) => {
                        if wait_reconnect_delay(&mut stop_rx, delay_ms).await {
                            return;
                        }
                        continue;
                    }
                    None => {
                        fail(&mut opened_tx, &events_tx, err).await;
                        return;
                    }
                }
            }
        };

        if response.status == http::StatusCode::NO_CONTENT {
            // 204 tells the client to stop reconnecting.
            complete_initial_open(&mut opened_tx, Ok(origin.clone()));
            return;
        }

        if !response.status.is_success() {
            let status = response.status;
            let message = format!("sse server returned status {}", status);
            let err = refused(SseErrorKind::HttpStatus, message, response, &mut stop_rx).await;
            fail(&mut opened_tx, &events_tx, err).await;
            return;
        }

        let content_type = response
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !content_type.starts_with("text/event-stream") {
            let message = format!(
                "invalid sse content-type: {}",
                if content_type.is_empty() {
                    "<empty>"
                } else {
                    &content_type
                }
            );
            let err = refused(SseErrorKind::ContentType, message, response, &mut stop_rx).await;
            fail(&mut opened_tx, &events_tx, err).await;
            return;
        }

        complete_initial_open(&mut opened_tx, Ok(origin.clone()));
        retry.opened();

        let mut body_rx = match response.body {
            HttpBody::Stream(rx) => rx,
            HttpBody::Small(bytes) => {
                let (tx, rx) = mpsc::channel::<Result<Bytes, String>>(1);
                let _ = tx.send(Ok(bytes)).await;
                rx
            }
            HttpBody::Empty => mpsc::channel::<Result<Bytes, String>>(1).1,
        };

        let mut line_buf: Vec<u8> = Vec::new();
        let mut pending = PendingEvent::default();
        let end = loop {
            let next = tokio::select! {
                _ = stop_rx.recv() => {
                    let _ = attempt_abort_tx.send(());
                    return;
                }
                next = recv_chunk(&mut body_rx, options.idle_timeout) => next,
            };
            match next {
                Ok(Some(Ok(chunk))) => {
                    line_buf.extend_from_slice(&chunk);
                    if parse_available_events(
                        &mut line_buf,
                        &mut pending,
                        &events_tx,
                        &mut last_event_id,
                        &mut retry,
                        &origin,
                    )
                    .await
                    .is_err()
                    {
                        // The consumer is gone.
                        let _ = attempt_abort_tx.send(());
                        return;
                    }
                }
                Ok(Some(Err(e))) => break StreamEnd::Failed(e),
                Ok(None) => break StreamEnd::Closed,
                Err(idle) => break StreamEnd::Idle(idle),
            }
        };
        let _ = attempt_abort_tx.send(());

        if !line_buf.is_empty() {
            // Treat trailing bytes without newline as one final line.
            line_buf.push(b'\n');
            let _ = parse_available_events(
                &mut line_buf,
                &mut pending,
                &events_tx,
                &mut last_event_id,
                &mut retry,
                &origin,
            )
            .await;
        }
        if flush_pending_event(
            &mut pending,
            &events_tx,
            &mut last_event_id,
            &mut retry,
            &origin,
        )
        .await
        .is_err()
        {
            return;
        }

        let err = match end {
            StreamEnd::Closed => None,
            StreamEnd::Failed(e) => Some(SseError::new(
                SseErrorKind::StreamFailed,
                format!("sse stream failed: {}", e),
            )),
            StreamEnd::Idle(idle) => Some(SseError::new(
                SseErrorKind::IdleTimeout,
                format!("sse stream sent nothing for {} ms", idle.as_millis()),
            )),
        };
        match retry.next_delay() {
            Some(delay_ms) => {
                if wait_reconnect_delay(&mut stop_rx, delay_ms).await {
                    return;
                }
            }
            None => {
                // A clean close without a retry left ends the stream.
                if let Some(err) = err {
                    let _ = events_tx.send(Err(err)).await;
                }
                return;
            }
        }
    }
}

/// The next body chunk, or `Err(idle)` when none came within `idle`.
async fn recv_chunk(
    body_rx: &mut mpsc::Receiver<Result<Bytes, String>>,
    idle: Option<Duration>,
) -> Result<Option<Result<Bytes, String>>, Duration> {
    match idle {
        Some(idle) => tokio::time::timeout(idle, body_rx.recv())
            .await
            .map_err(|_| idle),
        None => Ok(body_rx.recv().await),
    }
}

/// The error for a refused response, carrying its status, headers and the
/// start of its body.
async fn refused(
    kind: SseErrorKind,
    message: String,
    response: HttpResponse,
    stop_rx: &mut mpsc::UnboundedReceiver<()>,
) -> SseError {
    let headers = response
        .headers
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_string(),
                String::from_utf8_lossy(value.as_bytes()).into_owned(),
            )
        })
        .collect();

    let mut body = Vec::new();
    let mut body_truncated = false;
    match response.body {
        HttpBody::Empty => {}
        HttpBody::Small(bytes) => body_truncated = append_capped(&mut body, &bytes),
        HttpBody::Stream(mut rx) => {
            let deadline = tokio::time::sleep(SSE_ERROR_BODY_READ_TIMEOUT);
            tokio::pin!(deadline);
            loop {
                tokio::select! {
                    _ = &mut deadline => break,
                    _ = stop_rx.recv() => break,
                    next = rx.recv() => match next {
                        Some(Ok(chunk)) => {
                            if append_capped(&mut body, &chunk) {
                                body_truncated = true;
                                break;
                            }
                        }
                        _ => break,
                    },
                }
            }
        }
    }

    SseError {
        kind,
        message,
        response: Some(SseErrorResponse {
            status: response.status.as_u16(),
            status_text: response
                .status
                .canonical_reason()
                .unwrap_or_default()
                .to_string(),
            headers,
            body: String::from_utf8_lossy(&body).into_owned(),
            body_truncated,
        }),
    }
}

/// Appends up to the error body limit; true when bytes were left out.
fn append_capped(body: &mut Vec<u8>, chunk: &[u8]) -> bool {
    let room = SSE_ERROR_BODY_LIMIT.saturating_sub(body.len());
    body.extend_from_slice(&chunk[..chunk.len().min(room)]);
    chunk.len() > room
}

async fn fail(
    opened_tx: &mut Option<oneshot::Sender<Result<String, SseError>>>,
    events_tx: &mpsc::Sender<Result<SseEvent, SseError>>,
    err: SseError,
) {
    complete_initial_open(opened_tx, Err(err.clone()));
    let _ = events_tx.send(Err(err)).await;
}

async fn wait_reconnect_delay(stop_rx: &mut mpsc::UnboundedReceiver<()>, delay_ms: u64) -> bool {
    let delay = tokio::time::sleep(Duration::from_millis(delay_ms.max(1)));
    tokio::pin!(delay);
    tokio::select! {
        _ = stop_rx.recv() => true,
        _ = &mut delay => false,
    }
}

fn build_sse_request(
    options: &SseConnectOptions,
    last_event_id: Option<&str>,
) -> Result<HttpRequest<BoxBody<Bytes, Error>>, String> {
    let uri = options.destination.to_url()?;
    let method = http::Method::from_bytes(options.method.as_bytes())
        .map_err(|_| format!("invalid sse method '{}'", options.method))?;

    let mut caller = http::HeaderMap::new();
    for (name, value) in &options.headers {
        let key = HeaderName::from_bytes(name.as_bytes())
            .map_err(|e| format!("invalid sse header name '{}': {}", name, e))?;
        let val = HeaderValue::from_str(value)
            .map_err(|e| format!("invalid sse header '{}' value: {}", name, e))?;
        caller.append(key, val);
    }

    let mut headers = http::HeaderMap::new();
    let defaults = [
        (header::ACCEPT, "text/event-stream".to_string()),
        (header::CACHE_CONTROL, "no-cache".to_string()),
        (header::USER_AGENT, crate::get_user_agent()),
    ];
    for (name, value) in defaults {
        if !caller.contains_key(&name) {
            let value = HeaderValue::from_str(&value)
                .map_err(|e| format!("invalid sse header '{}' value: {}", name, e))?;
            headers.insert(name, value);
        }
    }
    for (name, value) in caller.iter() {
        headers.append(name.clone(), value.clone());
    }
    if let Some(last_id) = last_event_id
        && !last_id.is_empty()
    {
        let value = HeaderValue::from_str(last_id)
            .map_err(|e| format!("invalid sse Last-Event-ID '{}': {}", last_id, e))?;
        headers.insert(HeaderName::from_static("last-event-id"), value);
    }

    let mut builder = HttpRequest::builder().method(method).uri(&uri);
    if let Some(slot) = builder.headers_mut() {
        *slot = headers;
    }

    let bytes = options.body.clone().unwrap_or_default();
    let body: BoxBody<Bytes, Error> = Full::new(bytes).map_err(|e| match e {}).boxed();
    builder
        .body(body)
        .map_err(|e| format!("failed to build sse request: {}", e))
}

fn parse_destination(url: &str) -> Result<SseDestination, String> {
    let parsed = url::Url::parse(url).map_err(|e| format!("invalid sse url: {}", e))?;

    let scheme = match parsed.scheme() {
        "http" => SseScheme::Http,
        "https" => SseScheme::Https,
        other => return Err(format!("unsupported sse url scheme: {}", other)),
    };

    let host = parsed
        .host_str()
        .ok_or_else(|| "sse url must contain a host".to_string())?;
    let target = match parsed.port() {
        Some(port) => format!("{}:{}", host, port),
        None => host.to_string(),
    };

    Ok(SseDestination {
        scheme,
        target,
        path: parsed.path().to_string(),
        query: parsed.query().map(|q| q.to_string()),
    })
}

async fn parse_available_events(
    line_buf: &mut Vec<u8>,
    pending: &mut PendingEvent,
    events_tx: &mpsc::Sender<Result<SseEvent, SseError>>,
    last_event_id: &mut Option<String>,
    retry: &mut RetryState,
    origin: &str,
) -> Result<(), String> {
    while let Some(pos) = line_buf.iter().position(|b| *b == b'\n') {
        let mut raw_line: Vec<u8> = line_buf.drain(..=pos).collect();
        if raw_line.last() == Some(&b'\n') {
            raw_line.pop();
        }
        if raw_line.last() == Some(&b'\r') {
            raw_line.pop();
        }

        let line = String::from_utf8_lossy(&raw_line).into_owned();
        if line.is_empty() {
            flush_pending_event(pending, events_tx, last_event_id, retry, origin).await?;
            continue;
        }
        if line.starts_with(':') {
            continue;
        }

        let (field, value) = if let Some((f, v)) = line.split_once(':') {
            (f, v.strip_prefix(' ').unwrap_or(v))
        } else {
            (line.as_str(), "")
        };

        match field {
            "event" => pending.event = Some(value.to_string()),
            "data" => pending.data_lines.push(value.to_string()),
            "id" if !value.contains('\0') => pending.id = Some(value.to_string()),
            "retry" => {
                if let Ok(v) = value.parse::<u64>() {
                    pending.retry_ms = Some(v);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

async fn flush_pending_event(
    pending: &mut PendingEvent,
    events_tx: &mpsc::Sender<Result<SseEvent, SseError>>,
    last_event_id: &mut Option<String>,
    retry: &mut RetryState,
    origin: &str,
) -> Result<(), String> {
    if let Some(retry_ms) = pending.retry_ms.take() {
        retry.server_retry(retry_ms);
    }

    if let Some(id) = pending.id.take() {
        *last_event_id = Some(id);
    }

    if pending.data_lines.is_empty() {
        pending.event = None;
        return Ok(());
    }

    let evt = SseEvent {
        event: pending
            .event
            .take()
            .unwrap_or_else(|| "message".to_string()),
        data: pending.data_lines.join("\n"),
        id: last_event_id.clone(),
        retry_ms: Some(retry.next_delay_ms),
        origin: origin.to_string(),
    };
    pending.data_lines.clear();

    events_tx
        .send(Ok(evt))
        .await
        .map_err(|_| "sse consumer dropped".to_string())
}

fn complete_initial_open(
    opened_tx: &mut Option<oneshot::Sender<Result<String, SseError>>>,
    result: Result<String, SseError>,
) {
    if let Some(tx) = opened_tx.take() {
        let _ = tx.send(result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::HeaderMap;
    use axum::response::IntoResponse;
    use axum::routing::get;
    use axum::{Router, response::Response as AxumResponse};
    use std::convert::Infallible;
    use std::sync::Arc;
    use tokio::sync::mpsc;
    use tokio_stream::{self as stream, wrappers::ReceiverStream};

    // Pool starts lazily on first spawn/handle; nothing to do here.

    struct DenyExampleGuard;

    impl crate::http::NetworkAccessGuard for DenyExampleGuard {
        fn check_access(&self, uri: &crate::http::Uri) -> Result<(), crate::http::HttpError> {
            if uri.host() == Some("denied.example.com") {
                return Err(crate::http::HttpError::access_denied(
                    "network access denied",
                ));
            }
            Ok(())
        }
    }

    async fn spawn_sse_server() -> std::net::SocketAddr {
        async fn live_small() -> impl IntoResponse {
            let (tx, rx) = mpsc::channel(2);
            tokio::spawn(async move {
                let _ = tx
                    .send(Ok::<_, Infallible>("data: live-small\n\n".to_string()))
                    .await;
                tokio::time::sleep(Duration::from_millis(800)).await;
                let _ = tx
                    .send(Ok::<_, Infallible>(": keep-alive\n\n".to_string()))
                    .await;
            });

            AxumResponse::builder()
                .header(header::CONTENT_TYPE, "text/event-stream")
                .header(header::CACHE_CONTROL, "no-cache")
                .body(Body::from_stream(ReceiverStream::new(rx)))
                .unwrap()
        }

        async fn header_echo(headers: HeaderMap) -> impl IntoResponse {
            let tag = headers
                .get("x-test")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("-");
            let last_event_id = headers
                .get("last-event-id")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("-");
            let payload = format!("data: {}|{}\n\n", tag, last_event_id);
            let stream = stream::iter(vec![Ok::<_, Infallible>(payload)]);

            AxumResponse::builder()
                .header(header::CONTENT_TYPE, "text/event-stream")
                .header(header::CACHE_CONTROL, "no-cache")
                .body(Body::from_stream(stream))
                .unwrap()
        }

        let app = Router::new()
            .route("/live-small", get(live_small))
            .route("/headers", get(header_echo));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        addr
    }

    #[test]
    fn connect_convenience_opens_and_receives_small_event() {
        let _guard = crate::client::test_guard();
        let handle = crate::RongExecutor::global().handle();
        handle.block_on(async {
            let addr = spawn_sse_server().await;
            let url = format!("http://{}/live-small", addr);

            let mut connection = connect(&url, None).expect("sse connection should start");
            let opened = connection.opened().await.expect("sse should open");
            assert_eq!(opened, format!("http://{}", addr));

            let event = tokio::time::timeout(Duration::from_millis(600), connection.events.recv())
                .await
                .expect("event should arrive before timeout")
                .expect("event channel should stay open")
                .expect("event should be ok");
            assert_eq!(event.event, "message");
            assert_eq!(event.data, "live-small");

            let second_open = connection
                .opened()
                .await
                .expect_err("open state is one-shot");
            assert!(second_open.message.contains("already consumed"));
            connection.close();
        });
    }

    #[test]
    fn connect_options_builder_sends_headers_and_last_event_id() {
        let _guard = crate::client::test_guard();
        let handle = crate::RongExecutor::global().handle();
        handle.block_on(async {
            let addr = spawn_sse_server().await;
            let url = format!("http://{}/headers", addr);
            let options = SseConnectOptions::new(&url)
                .expect("valid url")
                .with_header("x-test", "builder")
                .with_last_event_id("41")
                .with_request_timeout(Duration::from_secs(1))
                .with_connect_timeout(Duration::from_secs(1))
                .with_reconnect(SseReconnectOptions {
                    enabled: false,
                    ..Default::default()
                });

            let mut connection = connect_sse(options, None).expect("sse connection should start");
            let event = connection
                .events
                .recv()
                .await
                .expect("event channel should stay open")
                .expect("event should be ok");
            assert_eq!(event.data, "builder|41");
            connection.close();
        });
    }

    #[test]
    fn scoped_network_access_guard_blocks_connect_sse() {
        let handle = crate::RongExecutor::global().handle();
        handle.block_on(async {
            let err = crate::http::scope_network_access_guard(Arc::new(DenyExampleGuard), async {
                let mut connection = connect("http://denied.example.com/events", None)
                    .expect("sse connection should start");
                connection.opened().await.expect_err("sse should be denied")
            })
            .await;

            assert_eq!(err.kind, SseErrorKind::AccessDenied);
            assert_eq!(err.message, "sse request failed: network access denied");
        });
    }

    /// What the scripted server does with one accepted connection.
    enum Step {
        /// Read the request, then close without answering.
        Drop,
        /// Read the request and never answer; wait for the client to leave.
        Stall,
        /// Write these raw bytes after the request, then close.
        Raw(String),
        /// Answer `200 text/event-stream` (chunked), write each part after its
        /// delay, then end as `end` says.
        Stream {
            parts: Vec<(u64, &'static str)>,
            end: End,
        },
    }

    enum End {
        /// Terminate the chunked body and close: a clean server close.
        Close,
        /// Close mid-body: a dropped stream.
        Break,
        /// Keep the socket open until the client closes it.
        Hold,
    }

    struct Script {
        addr: std::net::SocketAddr,
        /// Each request as received: head and body.
        requests: Arc<std::sync::Mutex<Vec<String>>>,
        /// Arrival time of each request.
        arrivals: Arc<std::sync::Mutex<Vec<tokio::time::Instant>>>,
        /// Connections the client closed while the server held them open.
        client_closed: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Script {
        fn url(&self, path: &str) -> String {
            format!("http://{}{}", self.addr, path)
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }

        fn arrivals(&self) -> Vec<tokio::time::Instant> {
            self.arrivals.lock().unwrap().clone()
        }
    }

    /// The value of every header `name` in a raw request.
    fn header_values(request: &str, name: &str) -> Vec<String> {
        let head = request.split("\r\n\r\n").next().unwrap_or_default();
        head.lines()
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .filter(|(n, _)| n.trim().eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim().to_string())
            .collect()
    }

    fn request_body(request: &str) -> &str {
        request.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("")
    }

    async fn read_request(socket: &mut tokio::net::TcpStream) -> Option<String> {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..end]).into_owned();
                let length = header_values(&head, "content-length")
                    .first()
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(0);
                while buf.len() < end + 4 + length {
                    let n = socket.read(&mut chunk).await.ok()?;
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                return Some(String::from_utf8_lossy(&buf).into_owned());
            }
            let n = socket.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
    }

    /// Wait until the peer closes, discarding anything it sends.
    async fn wait_peer_close(socket: &mut tokio::net::TcpStream) {
        use tokio::io::AsyncReadExt;
        let mut chunk = [0u8; 1024];
        while let Ok(n) = socket.read(&mut chunk).await {
            if n == 0 {
                break;
            }
        }
    }

    /// A raw HTTP/1.1 server that answers each connection with the next step;
    /// connections past the script are dropped.
    async fn spawn_script(steps: Vec<Step>) -> Script {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let arrivals = Arc::new(std::sync::Mutex::new(Vec::new()));
        let client_closed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let script = Script {
            addr,
            requests: requests.clone(),
            arrivals: arrivals.clone(),
            client_closed: client_closed.clone(),
        };
        tokio::spawn(async move {
            let mut steps = steps.into_iter();
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let step = steps.next().unwrap_or(Step::Drop);
                let requests = requests.clone();
                let arrivals = arrivals.clone();
                let client_closed = client_closed.clone();
                tokio::spawn(async move {
                    let Some(request) = read_request(&mut socket).await else {
                        return;
                    };
                    arrivals.lock().unwrap().push(tokio::time::Instant::now());
                    requests.lock().unwrap().push(request);
                    match step {
                        Step::Drop => {}
                        Step::Stall => wait_peer_close(&mut socket).await,
                        Step::Raw(raw) => {
                            let _ = socket.write_all(raw.as_bytes()).await;
                            let _ = socket.shutdown().await;
                        }
                        Step::Stream { parts, end } => {
                            let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\
                                        transfer-encoding: chunked\r\nconnection: close\r\n\r\n";
                            if socket.write_all(head.as_bytes()).await.is_err() {
                                return;
                            }
                            for (delay_ms, part) in parts {
                                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                                let chunk = format!("{:x}\r\n{}\r\n", part.len(), part);
                                if socket.write_all(chunk.as_bytes()).await.is_err() {
                                    return;
                                }
                            }
                            match end {
                                End::Close => {
                                    let _ = socket.write_all(b"0\r\n\r\n").await;
                                    let _ = socket.shutdown().await;
                                }
                                End::Break => {}
                                End::Hold => {
                                    wait_peer_close(&mut socket).await;
                                    client_closed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                }
                            }
                        }
                    }
                });
            }
        });
        script
    }

    fn reconnect(base_ms: u64, max_ms: u64, max_retries: Option<u32>) -> SseReconnectOptions {
        SseReconnectOptions {
            enabled: true,
            max_retries,
            base_delay: Duration::from_millis(base_ms),
            max_delay: Duration::from_millis(max_ms),
        }
    }

    fn no_reconnect() -> SseReconnectOptions {
        SseReconnectOptions {
            enabled: false,
            ..Default::default()
        }
    }

    async fn next_event(connection: &mut SseConnection) -> Result<SseEvent, SseError> {
        tokio::time::timeout(Duration::from_secs(5), connection.events.recv())
            .await
            .expect("event should arrive in time")
            .expect("event channel should stay open")
    }

    async fn expect_end(connection: &mut SseConnection) {
        let next = tokio::time::timeout(Duration::from_secs(5), connection.events.recv())
            .await
            .expect("stream should end in time");
        assert!(next.is_none(), "stream should end, got {:?}", next);
    }

    fn run_script_test<F: std::future::Future<Output = ()>>(f: F) {
        let _guard = crate::client::test_guard();
        crate::RongExecutor::global().handle().block_on(f);
    }

    #[test]
    fn method_body_and_caller_headers_override_defaults() {
        run_script_test(async {
            let script = spawn_script(vec![
                Step::Stream {
                    parts: vec![(0, "data: a\n\n")],
                    end: End::Close,
                },
                Step::Stream {
                    parts: vec![(0, "data: b\n\n")],
                    end: End::Close,
                },
            ])
            .await;

            let options = SseConnectOptions::new(script.url("/rpc"))
                .unwrap()
                .with_method("POST")
                .with_body(Bytes::from_static(b"{\"q\":1}"))
                .with_header("accept", "application/x-ndjson, text/event-stream")
                .with_header("Cache-Control", "max-age=0")
                .with_header("x-test", "1")
                .with_reconnect(no_reconnect());
            let mut connection = connect_sse(options, None).unwrap();
            assert_eq!(next_event(&mut connection).await.unwrap().data, "a");
            expect_end(&mut connection).await;

            let mut connection = connect_sse(
                SseConnectOptions::new(script.url("/plain"))
                    .unwrap()
                    .with_reconnect(no_reconnect()),
                None,
            )
            .unwrap();
            assert_eq!(next_event(&mut connection).await.unwrap().data, "b");
            expect_end(&mut connection).await;

            let requests = script.requests();
            let custom = &requests[0];
            assert!(custom.starts_with("POST /rpc HTTP/1.1"), "{custom}");
            assert_eq!(request_body(custom), "{\"q\":1}");
            assert_eq!(
                header_values(custom, "accept"),
                ["application/x-ndjson, text/event-stream"]
            );
            assert_eq!(header_values(custom, "cache-control"), ["max-age=0"]);
            assert_eq!(header_values(custom, "x-test"), ["1"]);
            assert_eq!(header_values(custom, "user-agent").len(), 1);

            let plain = &requests[1];
            assert!(plain.starts_with("GET /plain HTTP/1.1"), "{plain}");
            assert_eq!(request_body(plain), "");
            assert_eq!(header_values(plain, "accept"), ["text/event-stream"]);
            assert_eq!(header_values(plain, "cache-control"), ["no-cache"]);
        });
    }

    #[test]
    fn invalid_method_fails_before_sending() {
        run_script_test(async {
            let script = spawn_script(vec![]).await;
            let options = SseConnectOptions::new(script.url("/"))
                .unwrap()
                .with_method("BAD METHOD");
            let mut connection = connect_sse(options, None).unwrap();
            let err = connection.opened().await.unwrap_err();
            assert_eq!(err.kind, SseErrorKind::InvalidRequest);
            assert!(script.requests().is_empty());
        });
    }

    #[test]
    fn error_status_fails_at_once_with_response_and_capped_body() {
        run_script_test(async {
            let body = "x".repeat(SSE_ERROR_BODY_LIMIT + 4000);
            let raw = format!(
                "HTTP/1.1 503 Service Unavailable\r\ncontent-type: text/plain\r\n\
                 x-why: busy\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let script = spawn_script(vec![Step::Raw(raw)]).await;
            let options = SseConnectOptions::new(script.url("/"))
                .unwrap()
                .with_reconnect(reconnect(10, 20, None));
            let mut connection = connect_sse(options, None).unwrap();

            let err = connection.opened().await.unwrap_err();
            assert_eq!(err.kind, SseErrorKind::HttpStatus);
            let response = err.response.expect("response is kept");
            assert_eq!(response.status, 503);
            assert_eq!(response.status_text, "Service Unavailable");
            assert!(
                response
                    .headers
                    .contains(&("x-why".to_string(), "busy".to_string()))
            );
            assert_eq!(response.body.len(), SSE_ERROR_BODY_LIMIT);
            assert!(response.body_truncated);

            let event_err = next_event(&mut connection).await.unwrap_err();
            assert_eq!(event_err.kind, SseErrorKind::HttpStatus);
            expect_end(&mut connection).await;
            tokio::time::sleep(Duration::from_millis(150)).await;
            assert_eq!(script.requests().len(), 1, "an error status is not retried");
        });
    }

    #[test]
    fn wrong_content_type_fails_at_once_with_response() {
        run_script_test(async {
            let raw = "HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: 19\r\n\
                       connection: close\r\n\r\nnot an event stream"
                .to_string();
            let script = spawn_script(vec![Step::Raw(raw)]).await;
            let options = SseConnectOptions::new(script.url("/"))
                .unwrap()
                .with_reconnect(reconnect(10, 20, None));
            let mut connection = connect_sse(options, None).unwrap();

            let err = connection.opened().await.unwrap_err();
            assert_eq!(err.kind, SseErrorKind::ContentType);
            let response = err.response.expect("response is kept");
            assert_eq!(response.status, 200);
            assert_eq!(response.body, "not an event stream");
            assert!(!response.body_truncated);
            tokio::time::sleep(Duration::from_millis(150)).await;
            assert_eq!(script.requests().len(), 1);
        });
    }

    #[test]
    fn no_content_ends_the_stream_without_retry() {
        run_script_test(async {
            let raw = "HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n".to_string();
            let script = spawn_script(vec![Step::Raw(raw)]).await;
            let options = SseConnectOptions::new(script.url("/"))
                .unwrap()
                .with_reconnect(reconnect(10, 20, None));
            let mut connection = connect_sse(options, None).unwrap();
            connection.opened().await.expect("204 opens and ends");
            expect_end(&mut connection).await;
            tokio::time::sleep(Duration::from_millis(150)).await;
            assert_eq!(script.requests().len(), 1);
        });
    }

    #[test]
    fn failed_connections_retry_and_the_count_resets_after_open() {
        run_script_test(async {
            // maxRetries 2: two failures are allowed before each open, so the
            // third stream is reached only if the first open reset the count.
            let script = spawn_script(vec![
                Step::Drop,
                Step::Drop,
                Step::Stream {
                    parts: vec![(0, "id: 1\ndata: a\n\n")],
                    end: End::Break,
                },
                Step::Drop,
                Step::Stream {
                    parts: vec![(0, "id: 2\ndata: b\n\n")],
                    end: End::Close,
                },
            ])
            .await;
            let options = SseConnectOptions::new(script.url("/"))
                .unwrap()
                .with_reconnect(reconnect(10, 20, Some(2)));
            let mut connection = connect_sse(options, None).unwrap();

            let a = next_event(&mut connection).await.unwrap();
            assert_eq!((a.data.as_str(), a.id.as_deref()), ("a", Some("1")));
            let b = next_event(&mut connection).await.unwrap();
            assert_eq!((b.data.as_str(), b.id.as_deref()), ("b", Some("2")));
            // The script then drops every connection: two retries, then the error.
            let err = next_event(&mut connection).await.unwrap_err();
            assert_eq!(err.kind, SseErrorKind::ConnectionFailed);
            expect_end(&mut connection).await;

            let requests = script.requests();
            assert_eq!(requests.len(), 7);
            assert!(header_values(&requests[2], "last-event-id").is_empty());
            assert_eq!(header_values(&requests[3], "last-event-id"), ["1"]);
            assert_eq!(header_values(&requests[4], "last-event-id"), ["1"]);
            assert_eq!(header_values(&requests[5], "last-event-id"), ["2"]);
        });
    }

    #[test]
    fn failed_connection_without_reconnect_fails_open() {
        run_script_test(async {
            let script = spawn_script(vec![Step::Drop]).await;
            let options = SseConnectOptions::new(script.url("/"))
                .unwrap()
                .with_reconnect(no_reconnect());
            let mut connection = connect_sse(options, None).unwrap();
            let err = connection.opened().await.unwrap_err();
            assert_eq!(err.kind, SseErrorKind::ConnectionFailed);
            assert!(err.response.is_none());
        });
    }

    #[test]
    fn server_retry_sets_the_delay_clamped_to_max() {
        run_script_test(async {
            let script = spawn_script(vec![
                Step::Stream {
                    parts: vec![(0, "retry: 50\ndata: a\n\n")],
                    end: End::Close,
                },
                Step::Stream {
                    parts: vec![(0, "retry: 60000\ndata: b\n\n")],
                    end: End::Close,
                },
                Step::Stream {
                    parts: vec![(0, "data: c\n\n")],
                    end: End::Close,
                },
            ])
            .await;
            let options = SseConnectOptions::new(script.url("/"))
                .unwrap()
                .with_reconnect(reconnect(1500, 2000, None));
            let mut connection = connect_sse(options, None).unwrap();
            for expected in ["a", "b", "c"] {
                assert_eq!(next_event(&mut connection).await.unwrap().data, expected);
            }
            connection.close();

            let arrivals = script.arrivals();
            let first = arrivals[1] - arrivals[0];
            let second = arrivals[2] - arrivals[1];
            // `retry: 50` beats the 1500 ms base; `retry: 60000` is clamped to 2000 ms.
            assert!(first < Duration::from_millis(1000), "{first:?}");
            assert!(second >= Duration::from_millis(1900), "{second:?}");
            assert!(second < Duration::from_millis(4000), "{second:?}");
        });
    }

    #[test]
    fn clean_close_ends_without_reconnect_and_reconnects_with_it() {
        run_script_test(async {
            let script = spawn_script(vec![
                Step::Stream {
                    parts: vec![(0, "id: 7\ndata: only\n\n")],
                    end: End::Close,
                },
                Step::Stream {
                    parts: vec![(0, "id: 8\ndata: first\n\n")],
                    end: End::Close,
                },
                Step::Stream {
                    parts: vec![(0, "data: again\n\n")],
                    end: End::Close,
                },
            ])
            .await;

            let options = SseConnectOptions::new(script.url("/"))
                .unwrap()
                .with_reconnect(no_reconnect());
            let mut connection = connect_sse(options, None).unwrap();
            assert_eq!(next_event(&mut connection).await.unwrap().data, "only");
            expect_end(&mut connection).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(script.requests().len(), 1);

            let options = SseConnectOptions::new(script.url("/"))
                .unwrap()
                .with_reconnect(reconnect(10, 20, None));
            let mut connection = connect_sse(options, None).unwrap();
            assert_eq!(next_event(&mut connection).await.unwrap().data, "first");
            assert_eq!(next_event(&mut connection).await.unwrap().data, "again");
            connection.close();
            assert_eq!(header_values(&script.requests()[2], "last-event-id"), ["8"]);
        });
    }

    #[test]
    fn idle_timeout_drops_a_silent_stream_but_not_a_heartbeat() {
        run_script_test(async {
            let heartbeats = vec![
                (60, ": ping\n\n"),
                (60, ": ping\n\n"),
                (60, ": ping\n\n"),
                (60, ": ping\n\n"),
                (60, ": ping\n\n"),
                (0, "id: 1\ndata: a\n\n"),
            ];
            let script = spawn_script(vec![
                Step::Stream {
                    parts: heartbeats,
                    end: End::Hold,
                },
                Step::Stream {
                    parts: vec![(0, "data: b\n\n")],
                    end: End::Hold,
                },
            ])
            .await;
            let options = SseConnectOptions::new(script.url("/"))
                .unwrap()
                .with_idle_timeout(Duration::from_millis(150))
                .with_reconnect(reconnect(10, 20, None));
            let mut connection = connect_sse(options, None).unwrap();

            // 300 ms of comments under a 150 ms idle timeout keep the stream.
            assert_eq!(next_event(&mut connection).await.unwrap().data, "a");
            assert_eq!(script.requests().len(), 1);
            // Then silence: dropped, reconnected with the last id.
            assert_eq!(next_event(&mut connection).await.unwrap().data, "b");
            let requests = script.requests();
            assert_eq!(header_values(&requests[1], "last-event-id"), ["1"]);
            connection.close();
        });
    }

    #[test]
    fn idle_timeout_without_reconnect_is_a_timeout_error() {
        run_script_test(async {
            let script = spawn_script(vec![Step::Stream {
                parts: vec![(0, "data: a\n\n")],
                end: End::Hold,
            }])
            .await;
            let options = SseConnectOptions::new(script.url("/"))
                .unwrap()
                .with_idle_timeout(Duration::from_millis(100))
                .with_reconnect(no_reconnect());
            let mut connection = connect_sse(options, None).unwrap();
            assert_eq!(next_event(&mut connection).await.unwrap().data, "a");
            let err = next_event(&mut connection).await.unwrap_err();
            assert_eq!(err.kind, SseErrorKind::IdleTimeout);
            expect_end(&mut connection).await;
        });
    }

    #[test]
    fn request_timeout_is_a_timeout_error_and_does_not_bound_the_stream() {
        run_script_test(async {
            let script = spawn_script(vec![
                Step::Stall,
                Step::Stream {
                    parts: vec![(0, "data: a\n\n"), (400, "data: b\n\n")],
                    end: End::Close,
                },
            ])
            .await;
            let options = SseConnectOptions::new(script.url("/"))
                .unwrap()
                .with_request_timeout(Duration::from_millis(150))
                .with_reconnect(no_reconnect());
            let mut connection = connect_sse(options, None).unwrap();
            let err = connection.opened().await.unwrap_err();
            assert_eq!(err.kind, SseErrorKind::RequestTimeout);

            // The stream outlives the 150 ms request timeout once it has opened.
            let options = SseConnectOptions::new(script.url("/"))
                .unwrap()
                .with_request_timeout(Duration::from_millis(150))
                .with_reconnect(no_reconnect());
            let mut connection = connect_sse(options, None).unwrap();
            assert_eq!(next_event(&mut connection).await.unwrap().data, "a");
            assert_eq!(next_event(&mut connection).await.unwrap().data, "b");
            expect_end(&mut connection).await;
        });
    }

    #[test]
    fn close_and_drop_close_the_connection() {
        run_script_test(async {
            let script = spawn_script(vec![
                Step::Stream {
                    parts: vec![(0, "data: a\n\n")],
                    end: End::Hold,
                },
                Step::Stream {
                    parts: vec![(0, "data: b\n\n")],
                    end: End::Hold,
                },
            ])
            .await;
            let closed = |n: usize| {
                let counter = script.client_closed.clone();
                async move {
                    tokio::time::timeout(Duration::from_secs(3), async {
                        while counter.load(std::sync::atomic::Ordering::SeqCst) < n {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    })
                    .await
                    .expect("server should see the client close");
                }
            };

            let mut connection = connect_sse(
                SseConnectOptions::new(script.url("/"))
                    .unwrap()
                    .with_reconnect(no_reconnect()),
                None,
            )
            .unwrap();
            assert_eq!(next_event(&mut connection).await.unwrap().data, "a");
            connection.close();
            closed(1).await;

            let mut connection = connect_sse(
                SseConnectOptions::new(script.url("/"))
                    .unwrap()
                    .with_reconnect(no_reconnect()),
                None,
            )
            .unwrap();
            assert_eq!(next_event(&mut connection).await.unwrap().data, "b");
            drop(connection);
            closed(2).await;
        });
    }
}
