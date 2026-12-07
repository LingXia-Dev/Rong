use rong::{function::*, *};
use rong_event::{Emitter, EmitterExt, EventEmitter, EventKey};
use rong_exception::{DOMException, DOMExceptionName};
use std::rc::Rc;
use std::sync::Mutex;
use tokio::sync::watch;

// The AbortSignal interface represents a signal object that allows you to communicate
// with an asynchronous operation (such as a fetch request) and abort it if required
// via an AbortController object
/// One JS object per signal: its reason and listeners are held by that object.
/// Never make a second one from a clone of this value
/// (`Class::instance(signal.clone())`); hold the `JSObject` instead.
#[js_class(clone)]
pub struct AbortSignal {
    inner: Rc<Mutex<AbortSignalInner>>,
}

struct AbortSignalInner {
    aborted: bool,

    /// Why the operation was aborted, any JavaScript value; `None` is
    /// `undefined`. Held by the signal's JS object.
    reason: Option<Held<JSValue>>,

    emitter: EventEmitter,
    /// `Some(reason)` once aborted.
    sender: watch::Sender<Option<Option<Held<JSValue>>>>,
}

/// A structure with one sender and multiple receivers
/// Uses watch channel to implement, where the sender can send abort signals and
/// multiple receivers can subscribe and receive the signal
#[derive(Clone, Debug)]
pub struct AbortReceiver {
    inner: watch::Receiver<Option<Option<Held<JSValue>>>>,
    /// The signal's JS object, when this receiver keeps it: see
    /// [`keep_signal`](Self::keep_signal).
    signal: Option<Held<JSObject>>,
}

impl Default for AbortSignal {
    fn default() -> Self {
        Self::new()
    }
}

impl AbortSignal {
    fn lock_inner(&self) -> std::sync::MutexGuard<'_, AbortSignalInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn new() -> Self {
        let (sender, _) = watch::channel(None);
        Self {
            inner: Rc::new(Mutex::new(AbortSignalInner {
                emitter: EventEmitter::new(),
                aborted: false,
                reason: None,
                sender,
            })),
        }
    }

    /// A new signal's JS object.
    pub fn create(ctx: &JSContext) -> JSResult<JSObject> {
        Ok(Class::lookup::<AbortSignal>(ctx)?.instance(AbortSignal::new()))
    }

    /// Creates a new receiver
    /// Each receiver subscribes to the same sender, implementing a one-to-many
    /// communication pattern
    #[must_use]
    pub fn subscribe(&self) -> AbortReceiver {
        AbortReceiver {
            inner: self.lock_inner().sender.subscribe(),
            signal: None,
        }
    }

    /// The abort reason, `undefined` if none was given.
    pub fn reason(&self, ctx: &JSContext) -> JSResult<JSValue> {
        let reason = self.lock_inner().reason.clone();
        Ok(match reason {
            Some(reason) => reason.get(ctx)?.unwrap_or_else(|| JSValue::undefined(ctx)),
            None => JSValue::undefined(ctx),
        })
    }

    /// Stores `reason`, held by `owner`: this signal's JS object.
    pub(crate) fn store_reason(&self, owner: &JSObject, reason: JSValue) -> JSResult<()> {
        let reason = if reason.is_undefined() {
            None
        } else {
            Some(Held::new(owner, reason)?)
        };
        self.lock_inner().reason = reason;
        Ok(())
    }

    /// Marks the signal aborted with its current reason and wakes Rust
    /// receivers.
    fn mark_aborted(&self) {
        let mut inner = self.lock_inner();
        inner.aborted = true;
        let reason = inner.reason.clone();
        inner.sender.send_replace(Some(reason));
    }
}

impl AbortReceiver {
    /// Keeps the signal's JS object for as long as this receiver. The object
    /// holds the abort reason, and often nothing else keeps it: a signal made
    /// for one call, as in `fetch(url, { signal: AbortSignal.timeout(ms) })`,
    /// is gone once it has fired. A receiver that reports the reason needs
    /// this; one that only waits ([`aborted`](Self::aborted)) does not.
    ///
    /// Held from Rust until [`adopt`](Self::adopt) hands it to a host object.
    #[must_use]
    pub fn keep_signal(mut self, signal: &JSObject) -> Self {
        self.signal = Some(Held::unowned(&signal.context(), signal.clone()));
        self
    }

    /// Hands the kept signal to `owner`: the JS object of whatever holds this
    /// receiver past the call that made it.
    pub fn adopt(&self, owner: &JSObject) -> JSResult<()> {
        match &self.signal {
            Some(signal) => signal.adopt(owner),
            None => Ok(()),
        }
    }

    /// The same receiver with a hold of its own on the signal, for another
    /// owner: clones share one hold, and its one owner.
    pub fn detached(&self, ctx: &JSContext) -> JSResult<Self> {
        let signal = match &self.signal {
            Some(signal) => signal.get(ctx)?.map(|signal| Held::unowned(ctx, signal)),
            None => None,
        };
        Ok(Self {
            inner: self.inner.clone(),
            signal,
        })
    }

    /// Waits for the abort and returns its reason.
    pub async fn recv(&mut self, ctx: &JSContext) -> JSValue {
        match self.wait().await.map(|reason| reason.get(ctx)) {
            Some(Ok(Some(reason))) => reason,
            _ => JSValue::undefined(ctx),
        }
    }

    /// Waits for the abort, for a caller that needs no reason.
    pub async fn aborted(&mut self) {
        self.wait().await;
    }

    async fn wait(&mut self) -> Option<Held<JSValue>> {
        loop {
            if let Some(reason) = self.inner.borrow().clone() {
                return reason;
            }
            // waits for the next change to the value
            if self.inner.changed().await.is_err() {
                // The signal was dropped without aborting, so it never will. An
                // `Err` from `changed()` is immediate, and looping on it would
                // spin whichever task awaits this (every fetch with a signal
                // keeps one alive for its response) at full CPU.
                std::future::pending::<()>().await;
            }
        }
    }
}

#[js_class]
impl AbortSignal {
    #[js_method(constructor)]
    fn constructor() -> JSResult<()> {
        Err(HostError::new(
            rong::error::E_ILLEGAL_CONSTRUCTOR,
            "Failed to construct 'AbortSignal': Illegal constructor",
        )
        .with_name("TypeError")
        .into())
    }

    #[js_method(getter, enumerable, rename = "onabort")]
    fn get_on_abort(&self, ctx: JSContext) -> Option<JSFunc> {
        let emitter = self.lock_inner().emitter.clone();
        emitter.get_listener(&ctx, &EventKey::from("abort"))
    }

    #[js_method(setter, rename = "onabort")]
    fn set_on_abort(&self, this: This<JSObject>, listener: JSFunc) -> JSResult<()> {
        let key = EventKey::from("abort");
        Self::add_event_listener(this, key, listener, false, false)?;
        Ok(())
    }

    #[js_method(getter, enumerable)]
    pub fn aborted(&self) -> bool {
        self.lock_inner().aborted
    }

    #[js_method(getter, enumerable, rename = "reason")]
    fn get_reason(&self, ctx: JSContext) -> JSResult<JSValue> {
        self.reason(&ctx)
    }

    /// A setter always receives exactly one value, so this takes a plain
    /// `JSValue`: `signal.reason = undefined` stores `undefined` rather than
    /// being folded into "omitted" by `Optional`.
    #[js_method(setter, rename = "reason")]
    fn set_reason(&self, this: This<JSObject>, reason: JSValue) -> JSResult<()> {
        self.store_reason(&this, reason)
    }

    #[js_method(rename = "throwIfAborted")]
    fn throw_if_aborted(&self, ctx: JSContext) -> JSResult<JSValue> {
        let reason = self.reason(&ctx)?;
        Ok(if self.aborted() && !reason.is_undefined() {
            ctx.throw(reason)
        } else {
            JSValue::undefined(&ctx)
        })
    }

    /// static method takes an iterable of abort signals and returns an AbortSignal.
    /// The returned abort signal is aborted when any of the input iterable abort
    /// signals are aborted. The abort reason will be set to the reason of the first
    /// signal that is aborted. If any of the given abort signals are already aborted
    /// then so will be the returned AbortSignal.
    #[js_method]
    fn any(ctx: JSContext, signals: JSArray) -> JSResult<JSObject> {
        let new_signal = AbortSignal::create(&ctx)?;
        let mut unaborted_signals = Vec::with_capacity(signals.len()? as usize);

        for item in signals.iter::<JSObject>()? {
            let signal = item?;
            let source = signal.borrow::<AbortSignal>()?.clone();
            if source.aborted() {
                let target = new_signal.borrow::<AbortSignal>()?.clone();
                target.store_reason(&new_signal, source.reason(&ctx)?)?;
                // Not just the flag: Rust receivers learn of it from the channel.
                target.mark_aborted();
                return Ok(new_signal);
            }
            unaborted_signals.push(signal);
        }

        for signal in unaborted_signals {
            // Held by the source signal, which holds the listener too: the
            // dependent signal stays reachable while a source can abort it.
            let to_abort = Held::new(&signal, new_signal.clone())?;
            let notifier = JSFunc::new_once(&ctx, move |source: This<JSObject>| -> JSResult<()> {
                let ctx = source.context();
                let Some(to_abort) = to_abort.get(&ctx)? else {
                    return Ok(());
                };
                let reason = source.borrow::<AbortSignal>()?.reason(&ctx)?;
                let target = to_abort.borrow::<AbortSignal>()?.clone();
                if target.aborted() {
                    return Ok(());
                }
                target.store_reason(&to_abort, reason)?;
                Self::broadcast_abort(&ctx, This(to_abort))
            })?;
            Self::add_event_listener(This(signal), EventKey::from("abort"), notifier, false, true)?;
        }
        Ok(new_signal)
    }

    /// static method returns an AbortSignal that is already set as aborted, and
    /// which does not trigger an abort event
    #[js_method]
    fn abort(ctx: JSContext, reason: Optional<JSValue>) -> JSResult<JSObject> {
        let instance = Self::create(&ctx)?;
        let signal = instance.borrow::<AbortSignal>()?.clone();
        signal.store_reason(
            &instance,
            reason.0.unwrap_or_else(|| JSValue::undefined(&ctx)),
        )?;
        signal.mark_aborted();
        Ok(instance)
    }

    /// static method returns an AbortSignal that will automatically abort after a specified time
    /// The signal aborts with a TimeoutError DOMException on timeout.
    /// The "active" time in milliseconds before the returned AbortSignal will abort
    #[js_method]
    fn timeout(ctx: JSContext, time: u64) -> JSResult<JSObject> {
        let instance = Self::create(&ctx)?;
        let timeout_error = get_reason_or_dom_exception(&ctx, None, DOMExceptionName::TIMEOUT_ERR)?;
        instance
            .borrow::<AbortSignal>()?
            .store_reason(&instance, timeout_error)?;

        let instance_clone = instance.clone();
        ctx.spawn_task(async move {
            tokio::time::sleep(tokio::time::Duration::from_millis(time)).await;
            // Route through broadcast_abort so Rust subscribers on the
            // internal watch channel are woken alongside JS listeners.
            let task_ctx = instance_clone.context();
            let _ = Self::broadcast_abort(&task_ctx, This(instance_clone));
        });

        Ok(instance)
    }

    /// send abort signal to this
    pub(crate) fn broadcast_abort(ctx: &JSContext, this: This<JSObject>) -> JSResult<()> {
        let signal = this.borrow::<AbortSignal>()?.clone();
        let reason = get_reason_or_dom_exception(
            ctx,
            Some(signal.reason(ctx)?),
            DOMExceptionName::ABORT_ERR,
        )?;

        // Update observable state before emitting the event so handlers see `aborted === true`.
        signal.store_reason(&this, reason)?;
        signal.mark_aborted();

        Self::do_emit(This(this.0.clone()), EventKey::from("abort"), Rest(vec![]))?;
        Ok(())
    }
}

fn get_reason_or_dom_exception(
    ctx: &JSContext,
    reason: Option<JSValue>,
    name: DOMExceptionName,
) -> JSResult<JSValue> {
    let reason = match reason {
        Some(r) if !r.is_undefined() => r,
        _ => DOMException::create(ctx, "", name)?.into_js_value(),
    };
    Ok(reason)
}

impl Emitter for AbortSignal {
    fn get_event_emitter(&self) -> EventEmitter {
        self.lock_inner().emitter.clone()
    }
}
