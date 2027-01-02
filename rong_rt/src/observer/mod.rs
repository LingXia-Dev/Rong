//! Process-wide network observer (`network-observer` feature).
//!
//! Every request sent through `rong_rt`'s shared client (`http::send*`, SSE,
//! download, upload, and `fetch` in `rong_http`) reports its lifecycle to the
//! installed [`NetworkObserver`]. Without the feature, the hooks compile to
//! nothing; with it but no observer installed, each request pays one atomic load.

#[cfg(feature = "network-observer")]
pub use enabled::*;

#[cfg(feature = "network-observer")]
pub(crate) use enabled::{
    HopId, OwnerCapture, Recorder, blocked, current_connect_timings, tag_request,
};

#[cfg(not(feature = "network-observer"))]
pub(crate) use disabled::{HopId, OwnerCapture, Recorder, blocked, tag_request};

/// Which runtime API issued a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
#[cfg_attr(not(feature = "network-observer"), allow(dead_code))]
pub enum NetworkRequestKind {
    Fetch,
    Sse,
    Download,
    Upload,
    Other,
}

#[cfg(feature = "network-observer")]
mod enabled {
    use super::NetworkRequestKind;
    use bytes::Bytes;
    use http::{HeaderMap, Method, StatusCode, Uri, Version};
    use http_body::{Body, Frame, SizeHint};
    use http_body_util::{BodyExt, combinators::BoxBody};
    use hyper_util::client::legacy::connect::HttpInfo;
    use std::fmt;
    use std::future::Future;
    use std::net::SocketAddr;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, RwLock};
    use std::task::{Context, Poll};
    use std::time::{Duration, Instant, SystemTime};

    tokio::task_local! {
        static NETWORK_OWNER: NetworkOwner;
        static CONNECT_TIMINGS: Arc<ConnectTimings>;
    }

    static INSTALLED: AtomicBool = AtomicBool::new(false);
    static OBSERVER: RwLock<Option<Arc<dyn NetworkObserver>>> = RwLock::new(None);
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);

    /// Receives network events from every request in the process.
    ///
    /// Callbacks run inline and must be cheap and non-blocking: hand the event
    /// to a channel with `try_send` and do the work elsewhere. Events for one
    /// request may arrive on different threads: `RequestStart` on the sender's
    /// thread (the JS thread for `fetch`), the rest on executor threads.
    ///
    /// Per request: `RequestStart` comes first and exactly one `RequestEnd`
    /// comes last. Request-body chunks precede `ResponseHead` unless the server
    /// answers before reading the whole body, and `ResponseHead` precedes
    /// response-body chunks.
    pub trait NetworkObserver: Send + Sync + 'static {
        fn on_event(&self, event: NetworkEvent);
    }

    /// Install (`Some`) or remove (`None`) the process-wide observer.
    ///
    /// A request keeps reporting to the observer that saw it start, so its
    /// events stay paired even if the observer is swapped mid-flight.
    pub fn set_network_observer(observer: Option<Arc<dyn NetworkObserver>>) {
        let previous = {
            let mut slot = OBSERVER.write().unwrap_or_else(|e| e.into_inner());
            INSTALLED.store(observer.is_some(), Ordering::Release);
            std::mem::replace(&mut *slot, observer)
        };
        // The old observer's Drop may be arbitrary; run it outside the lock.
        drop(previous);
    }

    /// Whether an observer is currently installed.
    #[inline]
    pub fn network_observer_installed() -> bool {
        INSTALLED.load(Ordering::Acquire)
    }

    fn current_observer() -> Option<Arc<dyn NetworkObserver>> {
        if !network_observer_installed() {
            return None;
        }
        OBSERVER
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .cloned()
    }

    /// Process-unique request id.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
    pub struct NetworkRequestId(u64);

    impl NetworkRequestId {
        pub fn next() -> Self {
            Self(NEXT_ID.fetch_add(1, Ordering::Relaxed))
        }

        /// An id with a chosen value, for building synthetic events in tests.
        /// It is not reserved: real requests may reuse it.
        pub fn from_u64(id: u64) -> Self {
            Self(id)
        }

        pub fn as_u64(self) -> u64 {
            self.0
        }
    }

    /// Opaque attribution label (an app, a context, a subsystem). Cheap to clone.
    #[derive(Clone, PartialEq, Eq, Hash)]
    pub struct NetworkOwner(Arc<str>);

    impl NetworkOwner {
        pub fn new(owner: impl Into<Arc<str>>) -> Self {
            Self(owner.into())
        }

        pub fn as_str(&self) -> &str {
            &self.0
        }
    }

    impl From<&str> for NetworkOwner {
        fn from(value: &str) -> Self {
            Self::new(value)
        }
    }

    impl From<String> for NetworkOwner {
        fn from(value: String) -> Self {
            Self::new(value)
        }
    }

    impl fmt::Debug for NetworkOwner {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            fmt::Debug::fmt(&*self.0, f)
        }
    }

    impl fmt::Display for NetworkOwner {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }

    /// Attribute requests sent from `future` (and tasks it starts through
    /// `rong_rt`) to `owner`.
    pub async fn scope_network_owner<F, T>(owner: NetworkOwner, future: F) -> T
    where
        F: Future<Output = T>,
    {
        NETWORK_OWNER.scope(owner, future).await
    }

    /// Synchronous form of [`scope_network_owner`], for APIs such as
    /// `sse::connect_sse` that capture the owner when called.
    pub fn sync_scope_network_owner<F, T>(owner: NetworkOwner, f: F) -> T
    where
        F: FnOnce() -> T,
    {
        NETWORK_OWNER.sync_scope(owner, f)
    }

    /// The owner set by the innermost enclosing scope, if any.
    pub fn current_network_owner() -> Option<NetworkOwner> {
        NETWORK_OWNER.try_with(Clone::clone).ok()
    }

    /// Per-request attribution, carried in `http::Request::extensions()`.
    ///
    /// Requests without one get a fresh id, kind `Other`, and the owner of the
    /// scope that sends them.
    #[derive(Clone, Debug)]
    #[non_exhaustive]
    pub struct NetworkRequestTag {
        pub id: NetworkRequestId,
        pub owner: Option<NetworkOwner>,
        pub kind: NetworkRequestKind,
        /// The previous hop when this request follows a redirect; that hop's
        /// `ResponseHead` carries the redirect status and `Location`.
        pub redirected_from: Option<NetworkRequestId>,
    }

    impl NetworkRequestTag {
        /// New tag with a fresh id and the current scope's owner.
        pub fn new(kind: NetworkRequestKind) -> Self {
            Self {
                id: NetworkRequestId::next(),
                owner: current_network_owner(),
                kind,
                redirected_from: None,
            }
        }

        pub fn with_owner(mut self, owner: Option<NetworkOwner>) -> Self {
            self.owner = owner;
            self
        }

        pub fn with_redirected_from(mut self, from: Option<NetworkRequestId>) -> Self {
            self.redirected_from = from;
            self
        }

        /// Attach this tag to `request`, so a plain `http::send*` reports
        /// this kind and owner instead of `Other` and the scope's owner.
        pub fn insert_into<B>(self, request: &mut http::Request<B>) {
            request.extensions_mut().insert(self);
        }
    }

    #[derive(Clone, Debug)]
    #[non_exhaustive]
    pub struct NetworkRequestStart {
        pub id: NetworkRequestId,
        pub owner: Option<NetworkOwner>,
        pub kind: NetworkRequestKind,
        pub redirected_from: Option<NetworkRequestId>,
        pub method: Method,
        pub uri: Uri,
        pub headers: HeaderMap,
        /// Body length from the body itself or its `content-length` header;
        /// `None` for a stream of unknown length.
        pub body_size: Option<u64>,
        pub started_at: Instant,
        pub started_at_system: SystemTime,
    }

    impl NetworkRequestStart {
        /// A start event stamped now, with no owner, hop, headers, or body
        /// size. Assign the public fields to fill in the rest.
        pub fn new(
            id: NetworkRequestId,
            kind: NetworkRequestKind,
            method: Method,
            uri: Uri,
        ) -> Self {
            Self {
                id,
                owner: None,
                kind,
                redirected_from: None,
                method,
                uri,
                headers: HeaderMap::new(),
                body_size: None,
                started_at: Instant::now(),
                started_at_system: SystemTime::now(),
            }
        }
    }

    #[derive(Clone, Debug)]
    #[non_exhaustive]
    pub struct NetworkResponseHead {
        pub id: NetworkRequestId,
        pub status: StatusCode,
        pub version: Version,
        pub headers: HeaderMap,
        pub time_to_first_byte: Duration,
        /// Elapsed time from request start until the transport finished pulling
        /// the request body (including connection setup and request write), if
        /// observed before the response head arrived.
        pub request_sent: Option<Duration>,
        /// DNS lookup duration for a newly established connection.
        pub dns: Option<Duration>,
        /// TCP (and proxy CONNECT, if configured) connection duration for a
        /// newly established connection.
        pub connect: Option<Duration>,
        /// TLS handshake duration for a newly established HTTPS connection.
        pub tls: Option<Duration>,
        /// Whether this request reused a pooled keep-alive connection.
        pub connection_reused: bool,
        /// Remote peer socket address (e.g. `93.184.216.34:443`), when known.
        pub remote_addr: Option<SocketAddr>,
    }

    impl NetworkResponseHead {
        pub fn new(
            id: NetworkRequestId,
            status: StatusCode,
            version: Version,
            headers: HeaderMap,
            time_to_first_byte: Duration,
        ) -> Self {
            Self {
                id,
                status,
                version,
                headers,
                time_to_first_byte,
                request_sent: None,
                dns: None,
                connect: None,
                tls: None,
                connection_reused: false,
                remote_addr: None,
            }
        }

        pub fn with_request_sent(mut self, request_sent: Option<Duration>) -> Self {
            self.request_sent = request_sent;
            self
        }

        pub fn with_dns(mut self, dns: Option<Duration>) -> Self {
            self.dns = dns;
            self
        }

        pub fn with_connect(mut self, connect: Option<Duration>) -> Self {
            self.connect = connect;
            self
        }

        pub fn with_tls(mut self, tls: Option<Duration>) -> Self {
            self.tls = tls;
            self
        }

        pub fn with_connection_reused(mut self, connection_reused: bool) -> Self {
            self.connection_reused = connection_reused;
            self
        }

        pub fn with_remote_addr(mut self, remote_addr: Option<SocketAddr>) -> Self {
            self.remote_addr = remote_addr;
            self
        }
    }

    /// Body bytes for a [`NetworkEvent::RequestBodyChunk`] or
    /// [`NetworkEvent::ResponseBodyChunk`].
    #[derive(Clone, Debug)]
    #[non_exhaustive]
    pub struct NetworkBodyChunk {
        pub id: NetworkRequestId,
        pub chunk: Bytes,
        /// When the chunk was observed, before the observer was called.
        pub at: Instant,
    }

    impl NetworkBodyChunk {
        pub fn new(id: NetworkRequestId, chunk: Bytes, at: Instant) -> Self {
            Self { id, chunk, at }
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    #[non_exhaustive]
    pub enum NetworkOutcome {
        /// The response body was read to its end.
        Completed,
        Failed(String),
        /// The caller's abort signal fired.
        Aborted,
        /// The caller dropped the response before its end.
        Dropped,
        /// A network access guard denied the request; nothing was sent.
        Blocked(String),
    }

    #[derive(Clone, Debug)]
    #[non_exhaustive]
    pub struct NetworkRequestEnd {
        pub id: NetworkRequestId,
        pub outcome: NetworkOutcome,
        /// Response body bytes received, as they came off the connection
        /// (before any content decoding).
        pub response_bytes: u64,
        pub duration: Duration,
    }

    impl NetworkRequestEnd {
        pub fn new(
            id: NetworkRequestId,
            outcome: NetworkOutcome,
            response_bytes: u64,
            duration: Duration,
        ) -> Self {
            Self {
                id,
                outcome,
                response_bytes,
                duration,
            }
        }
    }

    #[derive(Clone, Debug)]
    #[non_exhaustive]
    pub enum NetworkEvent {
        RequestStart(NetworkRequestStart),
        /// Request body bytes as the connection pulls them.
        RequestBodyChunk(NetworkBodyChunk),
        ResponseHead(NetworkResponseHead),
        /// Response body bytes as the connection delivers them, before the
        /// caller sees them and before any content decoding.
        ResponseBodyChunk(NetworkBodyChunk),
        /// Always the last event for a started request.
        RequestEnd(NetworkRequestEnd),
    }

    impl NetworkEvent {
        /// The request this event belongs to.
        pub fn id(&self) -> NetworkRequestId {
            match self {
                Self::RequestStart(e) => e.id,
                Self::RequestBodyChunk(c) | Self::ResponseBodyChunk(c) => c.id,
                Self::ResponseHead(e) => e.id,
                Self::RequestEnd(e) => e.id,
            }
        }
    }

    /// Hop id threaded through crate-internal redirect loops.
    #[derive(Clone, Copy)]
    pub(crate) struct HopId(Option<NetworkRequestId>);

    impl HopId {
        /// A request that does not follow a redirect.
        pub(crate) const FIRST: Self = Self(None);
    }

    pub(crate) fn tag_request<B>(
        request: &mut http::Request<B>,
        kind: NetworkRequestKind,
        redirected_from: HopId,
    ) -> HopId {
        if !network_observer_installed() {
            return HopId::FIRST;
        }
        let tag = NetworkRequestTag::new(kind).with_redirected_from(redirected_from.0);
        let id = tag.id;
        request.extensions_mut().insert(tag);
        HopId(Some(id))
    }

    fn content_length<B>(request: &http::Request<B>) -> Option<u64> {
        request
            .headers()
            .get(http::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
    }

    fn start_event<B>(
        request: &http::Request<B>,
        body_size: Option<u64>,
        started: Instant,
    ) -> NetworkRequestStart {
        let tag = request
            .extensions()
            .get::<NetworkRequestTag>()
            .cloned()
            .unwrap_or_else(|| NetworkRequestTag::new(NetworkRequestKind::Other));
        NetworkRequestStart {
            id: tag.id,
            owner: tag.owner,
            kind: tag.kind,
            redirected_from: tag.redirected_from,
            method: request.method().clone(),
            uri: request.uri().clone(),
            headers: request.headers().clone(),
            body_size: body_size.or_else(|| content_length(request)),
            started_at: started,
            started_at_system: SystemTime::now(),
        }
    }

    /// Report a request that a network access guard denied before sending:
    /// `RequestStart` then `RequestEnd` with [`NetworkOutcome::Blocked`].
    /// Owner, kind, and hop come from the request's [`NetworkRequestTag`].
    pub fn notify_network_blocked<B>(request: &http::Request<B>, reason: &str) {
        let Some(observer) = current_observer() else {
            return;
        };
        let started = Instant::now();
        let start = start_event(request, None, started);
        let id = start.id;
        observer.on_event(NetworkEvent::RequestStart(start));
        observer.on_event(NetworkEvent::RequestEnd(NetworkRequestEnd::new(
            id,
            NetworkOutcome::Blocked(reason.to_string()),
            0,
            started.elapsed(),
        )));
    }

    pub(crate) fn blocked<B>(request: &http::Request<B>, reason: &str) {
        notify_network_blocked(request, reason);
    }

    /// Owner captured on the calling side, re-entered on the executor.
    pub(crate) struct OwnerCapture(Option<NetworkOwner>);

    impl OwnerCapture {
        pub(crate) fn capture() -> Self {
            Self(current_network_owner())
        }

        pub(crate) async fn scope<F: Future>(self, future: F) -> F::Output {
            match self.0 {
                Some(owner) => scope_network_owner(owner, future).await,
                None => future.await,
            }
        }
    }

    const UNSET_NS: u64 = u64::MAX;

    #[derive(Default)]
    struct ConnectTimingsInner {
        dns: Option<Duration>,
        tcp_total: Option<Duration>,
        tls: Option<Duration>,
        connected: bool,
        /// Local address of the connection opened for this request.
        local_addr: Option<SocketAddr>,
        remote_addr: Option<SocketAddr>,
    }

    /// Per-request connection setup timing collector, scoped around `client.request(req)`.
    #[derive(Default)]
    pub(crate) struct ConnectTimings {
        inner: Mutex<ConnectTimingsInner>,
    }

    pub(super) struct ConnectSnapshot {
        pub(super) dns: Option<Duration>,
        pub(super) connect: Option<Duration>,
        pub(super) tls: Option<Duration>,
        pub(super) connection_reused: bool,
        pub(super) remote_addr: Option<SocketAddr>,
    }

    impl ConnectTimings {
        pub(crate) fn begin_attempt(&self) {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            *inner = ConnectTimingsInner::default();
        }

        pub(crate) fn record_dns(&self, duration: Duration, addr: Option<SocketAddr>) {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.dns = Some(duration);
            inner.remote_addr = inner.remote_addr.or(addr);
        }

        pub(crate) fn record_tcp(&self, tcp_and_dns: Duration, remote_addr: Option<SocketAddr>) {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.tcp_total = Some(tcp_and_dns);
            inner.remote_addr = remote_addr.or(inner.remote_addr);
        }

        pub(crate) fn record_connected(
            &self,
            total: Duration,
            is_https: bool,
            info: Option<&HttpInfo>,
        ) {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.connected = true;
            if is_https {
                let base = inner.tcp_total.unwrap_or(Duration::ZERO);
                inner.tls = Some(total.saturating_sub(base));
            }
            if let Some(info) = info {
                inner.local_addr = Some(info.local_addr());
                inner.remote_addr = Some(info.remote_addr());
            }
        }

        /// `used` is the connection that carried the response. The pool can hand
        /// a request an idle connection while the one opened for it is still in
        /// flight, so the recorded phases count only if the two are the same.
        pub(super) fn snapshot(&self, used: Option<&HttpInfo>) -> ConnectSnapshot {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let connect = inner
                .tcp_total
                .map(|t| t.saturating_sub(inner.dns.unwrap_or(Duration::ZERO)));
            let reused = !inner.connected
                || used.is_some_and(|info| inner.local_addr != Some(info.local_addr()));
            ConnectSnapshot {
                dns: inner.dns.filter(|_| !reused),
                connect: connect.filter(|_| !reused),
                tls: inner.tls.filter(|_| !reused),
                connection_reused: reused,
                remote_addr: used.map(|info| info.remote_addr()).or(inner.remote_addr),
            }
        }
    }

    pub(crate) fn current_connect_timings() -> Option<Arc<ConnectTimings>> {
        CONNECT_TIMINGS.try_with(Arc::clone).ok()
    }

    struct Active {
        observer: Arc<dyn NetworkObserver>,
        id: NetworkRequestId,
        started: Instant,
        request_sent_ns: Arc<AtomicU64>,
        connect_timings: Arc<ConnectTimings>,
        response_bytes: u64,
    }

    /// Lifecycle reporter for one request; emits `RequestEnd` exactly once.
    pub(crate) struct Recorder(Option<Active>);

    impl Recorder {
        /// Emits `RequestStart` and tees the request body. Must run on the
        /// calling side so the scope owner is still visible.
        pub(crate) fn start(request: &mut http::Request<BoxBody<Bytes, std::io::Error>>) -> Self {
            let Some(observer) = current_observer() else {
                return Self(None);
            };
            let started = Instant::now();
            let start = start_event(request, request.body().size_hint().exact(), started);
            let id = start.id;
            let declared_len = start.body_size;
            observer.on_event(NetworkEvent::RequestStart(start));
            let request_sent_ns = Arc::new(AtomicU64::new(UNSET_NS));
            let body = std::mem::replace(
                request.body_mut(),
                http_body_util::Empty::new().map_err(|e| match e {}).boxed(),
            );
            *request.body_mut() = ObservedBody {
                inner: body,
                observer: observer.clone(),
                id,
                started,
                declared_len,
                pulled: 0,
                request_sent_ns: request_sent_ns.clone(),
            }
            .boxed();
            Self(Some(Active {
                observer,
                id,
                started,
                request_sent_ns,
                connect_timings: Arc::new(ConnectTimings::default()),
                response_bytes: 0,
            }))
        }

        pub(crate) async fn scope_connect<F: Future>(&self, future: F) -> F::Output {
            if let Some(active) = &self.0 {
                CONNECT_TIMINGS
                    .scope(active.connect_timings.clone(), future)
                    .await
            } else {
                future.await
            }
        }

        pub(crate) fn response_head(&self, parts: &http::response::Parts) {
            if let Some(active) = &self.0 {
                let ttfb = active.started.elapsed();
                let snap = active
                    .connect_timings
                    .snapshot(parts.extensions.get::<HttpInfo>());
                let connect_sum = snap.dns.unwrap_or(Duration::ZERO)
                    + snap.connect.unwrap_or(Duration::ZERO)
                    + snap.tls.unwrap_or(Duration::ZERO);
                let raw_ns = active.request_sent_ns.load(Ordering::Acquire);
                let request_sent = (raw_ns != UNSET_NS)
                    .then(|| Duration::from_nanos(raw_ns).max(connect_sum).min(ttfb));
                active
                    .observer
                    .on_event(NetworkEvent::ResponseHead(NetworkResponseHead {
                        id: active.id,
                        status: parts.status,
                        version: parts.version,
                        headers: parts.headers.clone(),
                        time_to_first_byte: ttfb,
                        request_sent,
                        dns: snap.dns,
                        connect: snap.connect,
                        tls: snap.tls,
                        connection_reused: snap.connection_reused,
                        remote_addr: snap.remote_addr,
                    }));
            }
        }

        pub(crate) fn chunk(&mut self, chunk: &Bytes) {
            if let Some(active) = &mut self.0 {
                active.response_bytes += chunk.len() as u64;
                active
                    .observer
                    .on_event(NetworkEvent::ResponseBodyChunk(NetworkBodyChunk::new(
                        active.id,
                        chunk.clone(),
                        Instant::now(),
                    )));
            }
        }

        pub(crate) fn complete(&mut self) {
            self.end(NetworkOutcome::Completed);
        }

        pub(crate) fn fail(&mut self, message: &str) {
            self.end(NetworkOutcome::Failed(message.to_string()));
        }

        pub(crate) fn block(&mut self, reason: &str) {
            self.end(NetworkOutcome::Blocked(reason.to_string()));
        }

        pub(crate) fn abort(&mut self) {
            self.end(NetworkOutcome::Aborted);
        }

        fn end(&mut self, outcome: NetworkOutcome) {
            if let Some(active) = self.0.take() {
                active
                    .observer
                    .on_event(NetworkEvent::RequestEnd(NetworkRequestEnd {
                        id: active.id,
                        outcome,
                        response_bytes: active.response_bytes,
                        duration: active.started.elapsed(),
                    }));
            }
        }
    }

    impl Drop for Recorder {
        fn drop(&mut self) {
            self.end(NetworkOutcome::Dropped);
        }
    }

    struct ObservedBody {
        inner: BoxBody<Bytes, std::io::Error>,
        observer: Arc<dyn NetworkObserver>,
        id: NetworkRequestId,
        started: Instant,
        /// Body length known up front. hyper stops polling once it is written,
        /// so a streamed body never gets to report its own end.
        declared_len: Option<u64>,
        pulled: u64,
        request_sent_ns: Arc<AtomicU64>,
    }

    impl ObservedBody {
        fn stamp_sent(&self) {
            let elapsed = self
                .started
                .elapsed()
                .as_nanos()
                .min((u64::MAX - 1) as u128) as u64;
            let _ = self.request_sent_ns.compare_exchange(
                UNSET_NS,
                elapsed,
                Ordering::Release,
                Ordering::Relaxed,
            );
        }
    }

    impl Body for ObservedBody {
        type Data = Bytes;
        type Error = std::io::Error;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
            let poll = Pin::new(&mut self.inner).poll_frame(cx);
            match &poll {
                Poll::Ready(Some(Ok(frame))) => {
                    if let Some(data) = frame.data_ref()
                        && !data.is_empty()
                    {
                        self.pulled += data.len() as u64;
                        self.observer.on_event(NetworkEvent::RequestBodyChunk(
                            NetworkBodyChunk::new(self.id, data.clone(), Instant::now()),
                        ));
                    }
                    if self.inner.is_end_stream()
                        || self.declared_len.is_some_and(|len| self.pulled >= len)
                    {
                        self.stamp_sent();
                    }
                }
                Poll::Ready(None) => {
                    self.stamp_sent();
                }
                _ => {}
            }
            poll
        }

        fn is_end_stream(&self) -> bool {
            let ended = self.inner.is_end_stream();
            if ended {
                self.stamp_sent();
            }
            ended
        }

        fn size_hint(&self) -> SizeHint {
            self.inner.size_hint()
        }
    }
}

#[cfg(not(feature = "network-observer"))]
mod disabled {
    use super::NetworkRequestKind;
    use bytes::Bytes;
    use http_body_util::combinators::BoxBody;
    use std::future::Future;

    #[derive(Clone, Copy)]
    pub(crate) struct HopId;

    impl HopId {
        pub(crate) const FIRST: Self = Self;
    }

    #[inline(always)]
    pub(crate) fn tag_request<B>(
        _request: &mut http::Request<B>,
        _kind: NetworkRequestKind,
        _redirected_from: HopId,
    ) -> HopId {
        HopId
    }

    #[inline(always)]
    pub(crate) fn blocked<B>(_request: &http::Request<B>, _reason: &str) {}

    pub(crate) struct OwnerCapture;

    impl OwnerCapture {
        #[inline(always)]
        pub(crate) fn capture() -> Self {
            Self
        }

        #[inline(always)]
        pub(crate) async fn scope<F: Future>(self, future: F) -> F::Output {
            future.await
        }
    }

    pub(crate) struct Recorder;

    impl Recorder {
        #[inline(always)]
        pub(crate) fn start(_request: &mut http::Request<BoxBody<Bytes, std::io::Error>>) -> Self {
            Self
        }
        #[inline(always)]
        pub(crate) async fn scope_connect<F: Future>(&self, future: F) -> F::Output {
            future.await
        }
        #[inline(always)]
        pub(crate) fn response_head(&self, _parts: &http::response::Parts) {}
        #[inline(always)]
        pub(crate) fn chunk(&mut self, _chunk: &Bytes) {}
        #[inline(always)]
        pub(crate) fn complete(&mut self) {}
        #[inline(always)]
        pub(crate) fn fail(&mut self, _message: &str) {}
        #[inline(always)]
        pub(crate) fn block(&mut self, _reason: &str) {}
        #[inline(always)]
        pub(crate) fn abort(&mut self) {}
    }
}

#[cfg(all(test, feature = "network-observer"))]
mod tests;
