use rong::error::ErrorData;
use rong::function::*;
use rong::*;
use rong_rt::sse::{SseError, SseErrorKind};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

use crate::security::grant_network_access;

fn type_error(message: impl Into<String>) -> RongJSError {
    HostError::new(rong::error::E_TYPE, message)
        .with_name("TypeError")
        .into()
}

type EventReceiver = mpsc::Receiver<Result<rong_rt::sse::SseEvent, SseError>>;
type OpenedReceiver = oneshot::Receiver<Result<String, SseError>>;

/// The JS error for a failed connection: `code` says timeout / network /
/// permission, `reason` is the stable kind, and a refused response is kept on
/// `data` as `{ status, statusText, headers, body, bodyTruncated }`.
fn sse_error(err: SseError) -> RongJSError {
    let (code, name) = match err.kind {
        SseErrorKind::RequestTimeout | SseErrorKind::IdleTimeout => {
            (rong::error::E_TIMEOUT, "Error")
        }
        SseErrorKind::AccessDenied => (rong::error::E_PERMISSION_DENIED, "Error"),
        SseErrorKind::InvalidRequest => (rong::error::E_TYPE, "TypeError"),
        SseErrorKind::HttpStatus
        | SseErrorKind::ContentType
        | SseErrorKind::ConnectionFailed
        | SseErrorKind::StreamFailed => (rong::error::E_NETWORK, "Error"),
    };
    let mut host = HostError::new(code, err.message)
        .with_name(name)
        .with_reason(err.kind.as_str());
    if let Some(response) = err.response {
        let mut headers = BTreeMap::<String, String>::new();
        for (name, value) in response.headers {
            headers
                .entry(name)
                .and_modify(|joined| {
                    joined.push_str(", ");
                    joined.push_str(&value);
                })
                .or_insert(value);
        }
        let mut data = BTreeMap::<String, ErrorData>::new();
        data.insert("status".to_string(), response.status.into());
        data.insert("statusText".to_string(), response.status_text.into());
        data.insert("headers".to_string(), headers.into());
        data.insert("body".to_string(), response.body.into());
        data.insert("bodyTruncated".to_string(), response.body_truncated.into());
        host = host.with_data(data);
    }
    host.into()
}

fn positive_ms(opts: &JSObject, key: &str) -> Option<std::time::Duration> {
    opts.get::<_, f64>(key)
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| std::time::Duration::from_millis(v as u64))
}

/// `options.body`: a string, an ArrayBuffer or a Uint8Array (any typed array).
fn body_bytes(value: JSValue) -> JSResult<Vec<u8>> {
    if value.is_string() {
        let s: String = value.to_rust()?;
        return Ok(s.into_bytes());
    }
    if let Some(obj) = value.into_object() {
        if let Some(typed_array) = AnyJSTypedArray::from_object(obj.clone())
            && let Some(bytes) = typed_array.as_bytes()
        {
            return Ok(bytes.to_vec());
        }
        if let Some(buffer) = JSArrayBuffer::from_object(obj) {
            return Ok(buffer.as_bytes().to_vec());
        }
    }
    Err(type_error(
        "options.body must be a string, ArrayBuffer, or Uint8Array",
    ))
}

#[allow(clippy::upper_case_acronyms, clippy::type_complexity)]
#[js_class]
pub struct SSE {
    url: String,
    close_tx: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    _rt_close_tx: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    rx: Arc<Mutex<Option<EventReceiver>>>,
    opened_rx: Arc<Mutex<Option<OpenedReceiver>>>,
    state: Arc<Mutex<SseStreamState>>,
}

#[js_class]
impl SSE {
    #[js_method(constructor)]
    fn new(ctx: JSContext, url: String, options: Optional<JSObject>) -> JSResult<Self> {
        let parsed =
            url::Url::parse(&url).map_err(|e| type_error(format!("invalid url: {}", e)))?;
        let host = parsed
            .host_str()
            .ok_or_else(|| type_error("url must contain a valid host"))?;
        if let Err(e) = grant_network_access(host) {
            crate::observer::sse_blocked(&ctx, &url, &e.to_string());
            return Err(e);
        }

        let mut headers = Vec::new();
        let mut method = None;
        let mut body = None;
        let mut reconnect_opts = rong_rt::sse::SseReconnectOptions::default();
        let mut request_timeout = None;
        let mut idle_timeout = None;
        let mut abort_rx: Option<oneshot::Receiver<()>> = None;

        if let Some(opts) = options.0 {
            if opts.has_property("method")? {
                let value = opts.get::<_, JSValue>("method")?;
                if !value.is_undefined() && !value.is_null() {
                    if !value.is_string() {
                        return Err(type_error("options.method must be a string"));
                    }
                    let name: String = value.to_rust()?;
                    if http::Method::from_bytes(name.as_bytes()).is_err() {
                        return Err(type_error(format!("invalid method: {}", name)));
                    }
                    method = Some(name);
                }
            }

            if opts.has_property("body")? {
                let value = opts.get::<_, JSValue>("body")?;
                if !value.is_undefined() && !value.is_null() {
                    body = Some(body_bytes(value)?);
                }
            }

            if opts.has_property("headers")? {
                let value = opts.get::<_, JSValue>("headers")?;
                if !value.is_undefined() && !value.is_null() {
                    let obj = value
                        .into_object()
                        .ok_or_else(|| type_error("options.headers must be an object"))?;
                    headers = obj.entries_as::<String, String>().map_err(|_| {
                        type_error("options.headers must be string key/value pairs")
                    })?;
                }
            }

            if opts.has_property("reconnect")?
                && let Ok(reconnect_obj) = opts.get::<_, JSObject>("reconnect")
            {
                reconnect_opts.enabled = reconnect_obj.get::<_, bool>("enabled").unwrap_or(true);
                if let Ok(v) = reconnect_obj.get::<_, f64>("baseDelayMs")
                    && v.is_finite()
                    && v >= 0.0
                {
                    reconnect_opts.base_delay = std::time::Duration::from_millis((v as u64).max(1));
                }
                if let Ok(v) = reconnect_obj.get::<_, f64>("maxDelayMs")
                    && v.is_finite()
                    && v >= 1.0
                {
                    reconnect_opts.max_delay = std::time::Duration::from_millis(v as u64);
                }
                reconnect_opts.max_retries = reconnect_obj
                    .get::<_, f64>("maxRetries")
                    .ok()
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .map(|v| v as u32);
            }

            request_timeout = positive_ms(&opts, "requestTimeoutMs");
            idle_timeout = positive_ms(&opts, "idleTimeoutMs");

            // AbortSignal support
            if opts.has_property("signal")? {
                let signal_val = opts.get::<_, JSValue>("signal")?;
                if !signal_val.is_undefined() && !signal_val.is_null() {
                    let signal_obj = signal_val
                        .into_object()
                        .ok_or_else(|| type_error("options.signal must be an AbortSignal"))?;
                    let signal = signal_obj
                        .borrow::<rong_abort::AbortSignal>()
                        .map_err(|_| type_error("options.signal must be an AbortSignal"))?;
                    let mut receiver = signal.subscribe();
                    let (tx, rx) = oneshot::channel::<()>();
                    abort_rx = Some(rx);
                    tokio::task::spawn_local(async move {
                        receiver.aborted().await;
                        let _ = tx.send(());
                    });
                }
            }
        }

        let mut rt_options = rong_rt::sse::SseConnectOptions::new(&url)
            .map_err(|e| type_error(format!("invalid url: {}", e)))?
            .with_reconnect(reconnect_opts);
        if let Some(method) = method {
            rt_options = rt_options.with_method(method);
        }
        if let Some(body) = body {
            rt_options = rt_options.with_body(body);
        }
        if let Some(request_timeout) = request_timeout {
            rt_options = rt_options.with_request_timeout(request_timeout);
        }
        if let Some(idle_timeout) = idle_timeout {
            rt_options = rt_options.with_idle_timeout(idle_timeout);
        }
        for (name, value) in headers {
            rt_options = rt_options.with_header(name, value);
        }

        let (close_tx, close_rx) = oneshot::channel::<()>();

        // Merge abort_rx and close_rx into a single signal for rong_rt
        let merged_abort_rx = if let Some(abort_rx) = abort_rx {
            let (merged_tx, merged_rx) = oneshot::channel::<()>();
            tokio::task::spawn_local(async move {
                tokio::select! {
                    _ = close_rx => {}
                    _ = abort_rx => {}
                }
                let _ = merged_tx.send(());
            });
            Some(merged_rx)
        } else {
            Some(close_rx)
        };

        let rt_conn = crate::observer::with_context_owner(&ctx, || {
            let connect = || rong_rt::sse::connect_sse(rt_options, merged_abort_rx);
            match crate::security::runtime_guard() {
                Some(guard) => rong_rt::http::sync_scope_network_access_guard(guard, connect),
                None => connect(),
            }
        })
        .map_err(|e| {
            HostError::new(rong::error::E_IO, format!("failed to connect SSE: {}", e))
                .with_name("TypeError")
        })?;
        let (rx, rt_close_tx, opened_rx) = rt_conn.into_parts_with_open();

        Ok(Self {
            url,
            close_tx: Arc::new(Mutex::new(Some(close_tx))),
            _rt_close_tx: Arc::new(Mutex::new(rt_close_tx)),
            opened_rx: Arc::new(Mutex::new(Some(opened_rx))),
            rx: Arc::new(Mutex::new(Some(rx))),
            state: Arc::new(Mutex::new(SseStreamState::Opening)),
        })
    }

    #[js_method]
    fn close(&self) {
        if let Ok(mut guard) = self.close_tx.lock()
            && let Some(tx) = guard.take()
        {
            let _ = tx.send(());
        }
        if let Ok(mut guard) = self._rt_close_tx.lock() {
            guard.take();
        }
        if let Ok(mut guard) = self.rx.lock() {
            guard.take();
        }
        if let Ok(mut guard) = self.opened_rx.lock() {
            guard.take();
        }
        if let Ok(mut guard) = self.state.lock() {
            *guard = SseStreamState::Done;
        }
    }

    #[js_method(getter)]
    fn url(&self) -> String {
        self.url.clone()
    }

    #[js_method]
    async fn next(&self, ctx: JSContext) -> JSResult<JSObject> {
        loop {
            let opening = {
                let guard = self.state.lock().map_err(|_| {
                    HostError::new(rong::error::E_INTERNAL, "SSE state is poisoned")
                })?;
                matches!(&*guard, SseStreamState::Opening)
            };

            if opening {
                let opened_rx = self.opened_rx.lock().ok().and_then(|mut g| g.take());
                let Some(opened_rx) = opened_rx else {
                    if let Ok(mut guard) = self.state.lock() {
                        *guard = SseStreamState::Done;
                    }
                    return Self::done_result(&ctx);
                };

                match opened_rx.await {
                    Ok(Ok(origin)) => {
                        if let Ok(mut guard) = self.state.lock() {
                            *guard = SseStreamState::Streaming { origin };
                        }
                        continue;
                    }
                    Ok(Err(err)) => {
                        self.close();
                        return Err(sse_error(err));
                    }
                    Err(_) => {
                        if let Ok(mut guard) = self.state.lock() {
                            *guard = SseStreamState::Done;
                        }
                        return Err(HostError::new(
                            rong::error::E_NETWORK,
                            "SSE connection failed",
                        )
                        .with_reason(SseErrorKind::ConnectionFailed.as_str())
                        .into());
                    }
                }
            }

            let origin = {
                let guard = self.state.lock().map_err(|_| {
                    HostError::new(rong::error::E_INTERNAL, "SSE state is poisoned")
                })?;
                match &*guard {
                    SseStreamState::Streaming { origin } => origin.clone(),
                    SseStreamState::Done => return Self::done_result(&ctx),
                    SseStreamState::Opening => continue,
                }
            };

            let mut rx = {
                let mut guard = self.rx.lock().map_err(|_| {
                    HostError::new(rong::error::E_INTERNAL, "SSE stream is poisoned")
                })?;
                guard.take()
            };

            let Some(mut rx) = rx.take() else {
                if let Ok(mut guard) = self.state.lock() {
                    *guard = SseStreamState::Done;
                }
                return Self::done_result(&ctx);
            };

            match rx.recv().await {
                Some(Ok(evt)) => {
                    if let Ok(mut guard) = self.rx.lock()
                        && guard.is_none()
                    {
                        *guard = Some(rx);
                    }
                    return Self::value_result(&ctx, &origin, evt);
                }
                Some(Err(err)) => {
                    self.close();
                    return Err(sse_error(err));
                }
                None => {
                    self.close();
                    return Self::done_result(&ctx);
                }
            }
        }
    }

    #[js_method(rename = "return")]
    async fn r#return(&self, ctx: JSContext) -> JSResult<JSObject> {
        self.close();
        Self::done_result(&ctx)
    }
}

enum SseStreamState {
    Opening,
    Streaming { origin: String },
    Done,
}

impl SSE {
    fn done_result(ctx: &JSContext) -> JSResult<JSObject> {
        let obj = JSObject::new(ctx);
        obj.set("done", true)?;
        obj.set("value", JSValue::undefined(ctx))?;
        Ok(obj)
    }

    fn value_result(
        ctx: &JSContext,
        origin: &str,
        evt: rong_rt::sse::SseEvent,
    ) -> JSResult<JSObject> {
        let obj = JSObject::new(ctx);
        obj.set("done", false)?;
        let value = JSObject::new(ctx);
        value.set("type", evt.event.as_str())?;
        value.set("data", evt.data.as_str())?;
        value.set("id", evt.id.as_deref().unwrap_or(""))?;
        value.set("origin", origin)?;
        obj.set("value", value)?;
        Ok(obj)
    }
}

pub(crate) fn init(ctx: &JSContext) -> JSResult<()> {
    ctx.register_hidden_class::<SSE>()?;
    let ctor = Class::lookup::<SSE>(ctx)?.clone();
    let proto = Class::prototype::<SSE>(ctx)?;
    rong::install_async_iterator_symbol(ctx, &proto)?;
    ctx.host_namespace().set("SSE", ctor)?;
    Ok(())
}
