use crate::writable::{WritableStream, WritableStreamDefaultWriter};
use bytes::{Bytes, BytesMut};
use rong::function::{JSClassRef, This};
use rong::*;
use rong_abort::{AbortReceiver, AbortSignal};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::{Future, pending, poll_fn};
use std::rc::Rc;
use std::sync::{Arc, Mutex as StdMutex};
use std::task::{Context, Poll, Waker};
use tokio::io::AsyncRead;
use tokio::sync::{Mutex, Notify, mpsc, oneshot, watch};

type StreamChunk = Result<Bytes, String>;
type StreamReceiver = mpsc::Receiver<StreamChunk>;
type ControlSender = mpsc::UnboundedSender<StreamChunk>;
type ControlReceiver = mpsc::UnboundedReceiver<StreamChunk>;
type SharedReceiverSlot = Arc<StdMutex<Option<StreamReceiver>>>;
type SharedReceiver = Arc<StdMutex<Option<StreamReceiver>>>;
type SharedSender = Arc<StdMutex<Option<ControlSender>>>;
type StreamInitializer = Rc<RefCell<Option<Box<dyn FnOnce() -> StreamReceiver>>>>;

#[derive(Clone, Default)]
struct AsyncReaderTaskRegistry {
    handles: Rc<RefCell<Vec<tokio::task::JoinHandle<()>>>>,
    sweep_at: Rc<Cell<usize>>,
}

impl AsyncReaderTaskRegistry {
    /// Finished handles are swept once the list has doubled since the last
    /// sweep, not on every push, so a burst of tracks stays linear.
    fn track(&self, handle: tokio::task::JoinHandle<()>) {
        let mut handles = self.handles.borrow_mut();
        if handles.len() >= self.sweep_at.get().max(64) {
            handles.retain(|task| !task.is_finished());
            self.sweep_at.set(handles.len() * 2);
        }
        handles.push(handle);
    }
}

impl JSRuntimeService for AsyncReaderTaskRegistry {
    fn on_shutdown(&self) {
        for handle in self.handles.borrow_mut().drain(..) {
            handle.abort();
        }
    }
}

/// A JS value kept by the stream's object, or from Rust while a consumer in
/// Rust reads: the script may drop the stream then, and its source goes on.
#[derive(Default)]
struct Kept {
    held: RefCell<Option<Held<JSObject>>>,
    pinned: RefCell<Option<JSObject>>,
}

impl Kept {
    fn keep(&self, stream: &JSObject, value: JSObject) -> JSResult<()> {
        *self.held.borrow_mut() = Some(Held::new(stream, value)?);
        Ok(())
    }

    /// `None` if there is no value, or its stream has been collected.
    fn get(&self, ctx: &JSContext) -> JSResult<Option<JSObject>> {
        let pinned = self.pinned.borrow().clone();
        if pinned.is_some() {
            return Ok(pinned);
        }
        let held = self.held.borrow().clone();
        match held {
            Some(held) => held.get(ctx),
            None => Ok(None),
        }
    }

    fn pin(&self, ctx: &JSContext) {
        if let Ok(value) = self.get(ctx) {
            *self.pinned.borrow_mut() = value;
        }
    }
}

/// The underlying source of a stream made by a script, and how far it has got.
/// Shared by the stream, its reader, its controller and the task that tells it
/// that its chunks have nowhere to go, so its `cancel` is called at most once,
/// whoever stops reading. A stream of the host's has no object here: dropping
/// the receiver stops it.
#[derive(Default)]
struct Source {
    object: Kept,
    /// The controller, kept for `pull`; a source without one has none here.
    controller: Kept,
    /// The context to read `object` in, until the source's chunks have all been
    /// forwarded or the context shuts down: see [`Attached`].
    ctx: RefCell<Option<JSContext>>,
    /// The stream was canceled, errored or read to its end: the source hears
    /// nothing more.
    over: Cell<bool>,
    /// The stream was canceled or read to its end or its error: it has nothing
    /// more to read, and keeps no receiver.
    ended: Cell<bool>,
    /// The error the stream was read to, for whoever reads it again.
    failure: RefCell<Option<String>>,
    /// The controller was closed; chunks before that may still be unread.
    closing: Cell<bool>,
    /// The controller reported an error, or `start` or `pull` failed.
    errored: Cell<bool>,
    /// Chunks enqueued that have not reached the stream's channel.
    backlog: Rc<Cell<usize>>,
    /// The stream's channel, to count the chunks in it.
    channel: RefCell<Option<mpsc::WeakSender<StreamChunk>>>,
    /// How much the stream wants to have ready before it is read.
    high_water: Cell<f64>,
    /// What the strategy's `size` made of each chunk not read yet, and maybe of
    /// some before; `None` without a `size`, when every chunk counts as one.
    sizes: RefCell<Option<VecDeque<f64>>>,
    /// Reads that wait for a chunk. A consumer in Rust counts as one for good.
    reads: Cell<usize>,
    /// The source has a `pull`.
    pulls: Cell<bool>,
    /// `start` has finished; `pull` waits for that.
    started: Cell<bool>,
    /// A call of `pull` has not settled, and whether to call it again then.
    pulling: Cell<bool>,
    pull_again: Cell<bool>,
    /// Something happened after which the stream may want another chunk.
    changed: Rc<Notify>,
    /// Pipes and tees that feed this stream: told why it was canceled, so they
    /// can pass the reason on.
    followers: RefCell<Vec<oneshot::Sender<JSValue>>>,
}

impl Source {
    /// Tells the source that nobody reads any more, unless it has ended.
    /// `drained` is whether the channel has no unread chunk.
    async fn cancel(
        self: Rc<Self>,
        ctx: JSContext,
        reason: JSValue,
        drained: bool,
    ) -> JSResult<()> {
        self.ended.set(true);
        if self.over.replace(true) || (self.closing.get() && self.backlog.get() == 0 && drained) {
            return Ok(());
        }
        for follower in self.followers.take() {
            let _ = follower.send(reason.clone());
        }
        let Some(object) = self.object.get(&ctx)? else {
            return Ok(());
        };
        if let Ok(cancel) = object.get::<_, JSFunc>("cancel") {
            cancel
                .call_async::<_, JSValue>(Some(object), (reason,))
                .await?;
        }
        Ok(())
    }

    /// Keeps what the source needs until its chunks have all been forwarded.
    fn pin(&self) {
        let ctx = self.ctx.borrow().clone();
        if let Some(ctx) = ctx {
            self.object.pin(&ctx);
            self.controller.pin(&ctx);
        }
    }

    /// Chunks enqueued that nobody has read.
    fn unread(&self) -> usize {
        let channel = self.channel.borrow();
        let channel = channel.as_ref().and_then(mpsc::WeakSender::upgrade);
        self.backlog.get() + channel.map_or(0, |tx| tx.max_capacity() - tx.capacity())
    }

    /// The room left in the queue. Below zero the source is ahead of its
    /// reader; `None` once the stream has failed.
    fn desired_size(&self) -> Option<f64> {
        if self.errored.get() {
            return None;
        }
        let unread = self.unread();
        if self.over.get() || (self.closing.get() && unread == 0) {
            return Some(0.0);
        }
        let queued = match self.sizes.borrow_mut().as_mut() {
            Some(sizes) => {
                let read = sizes.len().saturating_sub(unread);
                sizes.drain(..read);
                sizes.iter().sum()
            }
            None => unread as f64,
        };
        Some(self.high_water.get() - queued)
    }

    fn wants_chunk(&self) -> bool {
        !self.over.get()
            && !self.closing.get()
            && ((self.reads.get() > 0 && self.unread() == 0)
                || self.desired_size().is_some_and(|size| size > 0.0))
    }

    /// Has the stream's task see whether to call `pull`.
    fn wake(&self) {
        if self.pulls.get() {
            self.changed.notify_one();
        }
    }

    /// From now on somebody waits for every chunk.
    fn expect_reads(&self) {
        self.reads.set(self.reads.get() + 1);
        self.wake();
    }

    /// Calls `pull` if the stream wants a chunk: after `start`, and never while
    /// the last call has not settled.
    fn pull_if_wanted(self: &Rc<Self>, ctx: &JSContext) -> JSResult<()> {
        if !self.started.get() || !self.wants_chunk() {
            return Ok(());
        }
        if self.pulling.replace(true) {
            self.pull_again.set(true);
            return Ok(());
        }
        let source = self.clone();
        // Inside a call of its own, so that a promise `pull` returns already
        // rejected has its handler before the engine looks for one.
        JSFunc::new_once(ctx, move |ctx: JSContext| source.pull(&ctx))?.call(None, ())
    }

    fn pull(self: Rc<Self>, ctx: &JSContext) -> JSResult<()> {
        let (Some(object), Some(controller)) = (self.object.get(ctx)?, self.controller.get(ctx)?)
        else {
            return Ok(());
        };
        let feed = controller
            .borrow::<ReadableStreamDefaultController>()?
            .feed
            .clone();
        let result = object
            .get::<_, JSFunc>("pull")
            .and_then(|pull| pull.call::<_, JSValue>(Some(object), (controller,)));
        when_settled(ctx, result, move |result| match result {
            Ok(()) => {
                self.pulling.set(false);
                if self.pull_again.take() {
                    self.wake();
                }
            }
            Err(reason) => feed.fail(Some(reason)),
        })
    }

    /// Receives the reason this stream is canceled with.
    fn follow(&self) -> oneshot::Receiver<JSValue> {
        let (tx, rx) = oneshot::channel();
        let mut followers = self.followers.borrow_mut();
        followers.retain(|follower| !follower.is_closed());
        followers.push(tx);
        rx
    }

    /// Notes that `item`, which is no chunk, was the last thing to read.
    fn end(&self, item: &Option<StreamChunk>) {
        self.over.set(true);
        self.ended.set(true);
        if let Some(Err(error)) = item {
            *self.failure.borrow_mut() = Some(error.clone());
        }
    }
}

/// Lets go of what a [`Source`] holds from Rust. Owned by a task of the
/// context, so a source keeps neither its context nor its object after that.
struct Attached(Rc<Source>);

impl Drop for Attached {
    fn drop(&mut self) {
        let _ = self.0.object.pinned.take();
        let _ = self.0.controller.pinned.take();
        let _ = self.0.ctx.take();
    }
}

/// A read that waits for a chunk, for as long as it does. `pull` is called for
/// it even if the stream wants nothing ready.
struct Reading(Rc<Source>);

impl Reading {
    fn new(source: &Rc<Source>) -> Self {
        source.reads.set(source.reads.get() + 1);
        if source.unread() == 0 {
            source.wake();
        }
        Self(source.clone())
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.0.reads.set(self.0.reads.get() - 1);
    }
}

/// The writing end of a script's stream.
#[derive(Clone)]
struct Feed {
    tx: SharedSender,
    source: Rc<Source>,
}

impl Feed {
    fn is_open(&self) -> bool {
        !self.source.over.get() && self.tx.lock().is_ok_and(|tx| tx.is_some())
    }

    /// `size` is what the strategy makes of the chunk.
    fn send(&self, bytes: Bytes, size: f64) -> JSResult<()> {
        let sent = !self.source.over.get()
            && self
                .tx
                .lock()
                .map_err(|_| HostError::new(rong::error::E_INTERNAL, "Stream is poisoned"))?
                .as_ref()
                .is_some_and(|tx| tx.send(Ok(bytes)).is_ok());
        if !sent {
            return Err(closed_error());
        }
        self.source.backlog.set(self.source.backlog.get() + 1);
        if let Some(sizes) = self.source.sizes.borrow_mut().as_mut() {
            sizes.push_back(size);
        }
        self.source.wake();
        Ok(())
    }

    /// Ends the stream with an error, after the chunks before it.
    fn fail(&self, reason: Option<JSValue>) {
        let message = reason
            .and_then(|reason| reason.to_string_coerced().ok())
            .unwrap_or_else(|| "ReadableStream error".to_string());
        let tx = self.tx.lock().ok().and_then(|mut tx| tx.take());
        if let Some(tx) = tx {
            self.source.over.set(true);
            self.source.errored.set(true);
            if tx.send(Err(message)).is_ok() {
                self.source.backlog.set(self.source.backlog.get() + 1);
            }
        }
    }
}

/// Tells `then` once how `result`, which may be a promise, ended. The promise
/// keeps `then`, not Rust, so one that nothing can settle any more is collected.
fn when_settled(
    ctx: &JSContext,
    result: JSResult<JSValue>,
    then: impl Fn(Result<(), JSValue>) + 'static,
) -> JSResult<()> {
    let result = match result {
        Ok(result) => result,
        Err(error) => {
            then(Err(error.into_catch_value(ctx)));
            return Ok(());
        }
    };
    let Some(promise) = result.into_object() else {
        then(Ok(()));
        return Ok(());
    };
    let Ok(attach) = promise.get::<_, JSFunc>("then") else {
        then(Ok(()));
        return Ok(());
    };
    // A script's own thenable may call both, or throw after it called one.
    let settled = Cell::new(false);
    let settle = Rc::new(move |result| {
        if !settled.replace(true) {
            then(result);
        }
    });
    let fulfilled = {
        let settle = settle.clone();
        JSFunc::new(ctx, move || settle(Ok(())))?
    };
    let rejected = {
        let settle = settle.clone();
        JSFunc::new(
            ctx,
            move |ctx: JSContext, reason: function::Optional<JSValue>| {
                settle(Err(reason.0.unwrap_or_else(|| JSValue::undefined(&ctx))));
            },
        )?
    };
    if let Err(error) = attach.call::<_, JSValue>(Some(promise), (fulfilled, rejected)) {
        settle(Err(error.into_catch_value(ctx)));
    }
    Ok(())
}

/// The second argument of the constructor: how much to have ready, and the
/// function that measures a chunk.
fn queuing_strategy(strategy: Option<JSValue>) -> JSResult<(f64, Option<JSFunc>)> {
    let Some(strategy) = strategy.and_then(JSValue::into_object) else {
        return Ok((1.0, None));
    };
    let given = |name: &str| {
        let value = strategy.get::<_, JSValue>(name);
        value.is_ok_and(|value| !value.is_undefined())
    };
    let high_water: f64 = if given("highWaterMark") {
        strategy.get("highWaterMark")?
    } else {
        1.0
    };
    if high_water.is_nan() || high_water < 0.0 {
        return Err(HostError::new(
            rong::error::E_OUT_OF_RANGE,
            "highWaterMark must be a number that is not negative",
        )
        .with_name("RangeError")
        .into());
    }
    let size = if given("size") {
        Some(strategy.get("size")?)
    } else {
        None
    };
    Ok((high_water, size))
}

fn closed_error() -> RongJSError {
    HostError::new(rong::error::E_INVALID_STATE, "ReadableStream is closed").into()
}

/// A promise for `future`, which runs up to its first wait before this
/// returns, as the algorithms of the standard do.
fn start_now<F>(ctx: &JSContext, future: F) -> JSResult<Promise>
where
    F: Future<Output = JSResult<()>> + 'static,
{
    let mut future = Box::pin(future);
    match future
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    {
        Poll::Ready(result) => Promise::settled(ctx, result),
        Poll::Pending => Promise::from_future(ctx, None, future),
    }
}

fn released_error() -> RongJSError {
    HostError::new(rong::error::E_INVALID_STATE, "Reader was released")
        .with_name("TypeError")
        .into()
}

fn locked_error() -> RongJSError {
    HostError::new(rong::error::E_INVALID_STATE, "ReadableStream is locked")
        .with_name("TypeError")
        .into()
}

#[js_class]
pub struct ReadableStream {
    // A single-consumer source guarded by a lock; getReader() takes ownership.
    pub(crate) rx_slot: SharedReceiverSlot,
    initializer: StreamInitializer,
    source: Rc<Source>,
    // Whether a reader or a Rust consumer has the stream. An empty `rx_slot`
    // does not tell: a canceled stream and one iterated to its end have none.
    locked: Rc<Cell<bool>>,
}

/// What a reader may still do. A read in flight watches it: the source may
/// never produce again.
#[derive(Clone, Copy, PartialEq)]
enum ReaderState {
    Reading,
    Canceled,
    Released,
}

#[js_class]
pub struct ReadableStreamDefaultReader {
    // Reference to the owning stream's slot so releaseLock can return ownership.
    slot: SharedReceiverSlot,
    // Receiver owned by the reader while locked.
    rx: SharedReceiver,
    state: watch::Sender<ReaderState>,
    // Reads wait their turn: the channel wakes only the last one that polled it.
    turn: Rc<Mutex<()>>,
    locked: Rc<Cell<bool>>,
    source: Rc<Source>,
    // The stream, held by the reader's object: scripts often keep the reader only.
    stream: RefCell<Option<Held<JSObject>>>,
}

#[js_class]
pub struct ReadableStreamDefaultController {
    feed: Feed,
    /// The strategy's `size`, held by the controller's object.
    size: RefCell<Option<Held<JSFunc>>>,
}

impl ReadableStream {
    pub fn from_receiver(rx: StreamReceiver) -> Self {
        Self::from_slot(Arc::new(StdMutex::new(Some(rx))))
    }

    fn from_slot(rx_slot: SharedReceiverSlot) -> Self {
        Self {
            rx_slot,
            initializer: Rc::new(RefCell::new(None)),
            source: Rc::new(Source::default()),
            locked: Rc::new(Cell::new(false)),
        }
    }

    fn from_lazy_receiver<F>(init: F) -> Self
    where
        F: FnOnce() -> StreamReceiver + 'static,
    {
        Self {
            initializer: Rc::new(RefCell::new(Some(Box::new(init)))),
            ..Self::from_slot(Arc::new(StdMutex::new(None)))
        }
    }

    pub fn get_reader(&self) -> JSResult<ReadableStreamDefaultReader> {
        let rx = self.lock()?;
        Ok(ReadableStreamDefaultReader {
            slot: self.rx_slot.clone(),
            rx: Arc::new(StdMutex::new(Some(rx))),
            state: watch::Sender::new(ReaderState::Reading),
            turn: Rc::new(Mutex::new(())),
            locked: self.locked.clone(),
            source: self.source.clone(),
            stream: RefCell::new(None),
        })
    }

    /// Locks the stream for a reader. One that has ended gives its end again.
    fn lock(&self) -> JSResult<StreamReceiver> {
        if let Some(rx) = self.take_receiver() {
            return Ok(rx);
        }
        if self.locked.get() || !self.source.ended.get() {
            return Err(locked_error());
        }
        self.locked.set(true);
        let (tx, rx) = mpsc::channel(1);
        if let Some(error) = self.source.failure.borrow().clone() {
            let _ = tx.try_send(Err(error));
        }
        Ok(rx)
    }

    /// Takes the receiver and locks the stream; `None` if it has none to give.
    fn take_receiver(&self) -> Option<StreamReceiver> {
        let mut guard = self.rx_slot.lock().ok()?;
        if guard.is_none()
            && let Some(init) = self.initializer.borrow_mut().take()
        {
            *guard = Some(init());
        }
        let rx = guard.take()?;
        self.locked.set(true);
        Some(rx)
    }

    /// Stops the stream at once; the promise is for the source's `cancel`.
    fn cancel_with(&self, ctx: &JSContext, reason: JSValue) -> JSResult<Promise> {
        if self.locked.get() {
            return Promise::settled::<()>(ctx, Err(locked_error()));
        }
        let unread = self.initializer.borrow_mut().take();
        let rx = self
            .rx_slot
            .lock()
            .map_err(|_| HostError::new(rong::error::E_INTERNAL, "Stream is poisoned"))?
            .take();
        // Read to its end, or canceled before.
        if rx.is_none() && unread.is_none() {
            return Promise::settled(ctx, Ok(()));
        }
        let drained = rx.is_none_or(|rx| rx.is_empty());
        let cancel = self.source.clone().cancel(ctx.clone(), reason, drained);
        start_now(ctx, cancel)
    }
}

// Options for pipeTo
#[derive(FromJSObject, Default, Clone)]
struct PipeToOptions {
    #[js_name = "preventClose"]
    prevent_close: Option<bool>,
    #[js_name = "preventAbort"]
    prevent_abort: Option<bool>,
    #[js_name = "preventCancel"]
    prevent_cancel: Option<bool>,
    /// The signal's object: it holds the abort reason, so the pipe keeps it.
    signal: Option<JSObject>,
}

impl PipeToOptions {
    fn abort_receiver(&self) -> JSResult<Option<AbortReceiver>> {
        match &self.signal {
            Some(object) => Ok(Some(object.borrow::<AbortSignal>()?.subscribe())),
            None => Ok(None),
        }
    }
}

/// Waits for the abort and returns its reason; forever without a signal.
async fn aborted(signal: &mut Option<AbortReceiver>, ctx: &JSContext) -> JSValue {
    match signal {
        Some(signal) => signal.recv(ctx).await,
        None => pending().await,
    }
}

/// How a pipe's pump ended.
enum PipeEnd {
    /// The source closed.
    Done,
    /// The source failed; it needs no cancel.
    SourceFailed(RongJSError),
    /// The signal was aborted or the destination failed, for this reason.
    Stopped(JSValue),
}

#[js_class]
impl ReadableStream {
    #[js_method(constructor)]
    fn constructor(
        ctx: JSContext,
        underlying: function::Optional<JSValue>,
        strategy: function::Optional<JSValue>,
    ) -> JSResult<JSObject> {
        let (high_water, size) = queuing_strategy(strategy.0)?;
        let underlying = underlying.0.and_then(JSValue::into_object);
        let pulls = underlying
            .as_ref()
            .is_some_and(|source| source.get::<_, JSFunc>("pull").is_ok());

        // Create a basic channel-backed stream. With room for one chunk, the
        // forwarder below notices each one that is read, and so when to pull.
        let (tx, rx) = mpsc::channel::<StreamChunk>(if pulls { 1 } else { 16 });
        let (control_tx, mut control_rx): (ControlSender, ControlReceiver) =
            mpsc::unbounded_channel();
        let stream = Self::from_receiver(rx);
        let source = stream.source.clone();
        let obj = JSReadableStream::new(&ctx, stream)?.into_object();
        *source.channel.borrow_mut() = Some(tx.downgrade());
        source.high_water.set(high_water);
        source.pulls.set(pulls);
        *source.sizes.borrow_mut() = size.as_ref().map(|_| VecDeque::new());

        // Forward controller writes to the bounded stream channel in-order. The
        // forwarder touches no JavaScript, so a consumer in Rust still gets
        // every chunk when the context goes first.
        let backlog = source.backlog.clone();
        let changed = source.changed.clone();
        let (mut abandon, mut abandoned) = oneshot::channel::<()>();
        rong::spawn_local(async move {
            // A chunk was passed on, and `pull` not told yet that it was read.
            // Kept here rather than asked of the channel: a consumer on another
            // thread may have read the chunk by then.
            let mut unread = false;
            loop {
                let item = tokio::select! {
                    biased;
                    _ = tx.closed() => break,
                    item = control_rx.recv() => match item {
                        Some(item) => item,
                        None => return,
                    },
                    // The context is gone, and with it whoever could enqueue.
                    _ = abandon.closed() => return,
                    // The last chunk was read.
                    _ = tx.reserve(), if unread => {
                        unread = false;
                        changed.notify_one();
                        continue;
                    }
                };
                if tx.send(item).await.is_err() {
                    break;
                }
                backlog.set(backlog.get() - 1);
                // There was room for this one, so the one before it was read.
                if pulls && std::mem::replace(&mut unread, true) {
                    changed.notify_one();
                }
            }
            let _ = abandon.send(());
        });

        // Calls `pull` until the source is done or the receiver is gone. Who
        // canceled the stream has told the source; a consumer in Rust, such as
        // an upload that failed, has not.
        *source.ctx.borrow_mut() = Some(ctx.clone());
        let attached = Attached(source.clone());
        let task_ctx = ctx.clone();
        ctx.spawn_task(async move {
            let abandoned = loop {
                tokio::select! {
                    biased;
                    abandoned = &mut abandoned => break abandoned.is_ok(),
                    () = attached.0.changed.notified() => {
                        let _ = attached.0.pull_if_wanted(&task_ctx);
                    }
                }
            };
            if abandoned {
                let reason = JSValue::undefined(&task_ctx);
                let _ = attached.0.clone().cancel(task_ctx, reason, true).await;
            }
            drop(attached);
        });

        // If an underlying source is provided, call start(controller) if present
        if let Some(src) = underlying {
            source.object.keep(&obj, src.clone())?;
            let feed = Feed {
                tx: Arc::new(StdMutex::new(Some(control_tx))),
                source: source.clone(),
            };
            let controller = rong::Class::lookup::<ReadableStreamDefaultController>(&ctx)?
                .instance(ReadableStreamDefaultController {
                    feed: feed.clone(),
                    size: RefCell::new(None),
                });
            if let Some(size) = size {
                let size = Held::new(&controller, size)?;
                *controller
                    .borrow::<ReadableStreamDefaultController>()?
                    .size
                    .borrow_mut() = Some(size);
            }
            if pulls {
                source.controller.keep(&obj, controller.clone())?;
            }
            let result = match src.get::<_, JSFunc>("start") {
                Ok(start) => start.call(Some(src), (controller,))?,
                Err(_) => JSValue::undefined(&ctx),
            };
            when_settled(&ctx, Ok(result), move |result| match result {
                Ok(()) => {
                    source.started.set(true);
                    source.wake();
                }
                Err(reason) => feed.fail(Some(reason)),
            })?;
        }
        Ok(obj)
    }

    #[js_method(rename = "getReader")]
    fn js_get_reader(
        &self,
        ctx: JSContext,
        this: This<JSObject>,
    ) -> JSResult<ReadableStreamDefaultReader> {
        let reader = self.get_reader()?;
        *reader.stream.borrow_mut() = Some(Held::unowned(&ctx, this.0));
        Ok(reader)
    }

    #[js_method(getter)]
    fn locked(&self) -> bool {
        self.locked.get() || (readable_stream_is_locked(self) && !self.source.ended.get())
    }

    #[js_method]
    fn cancel(&self, ctx: JSContext, reason: function::Optional<JSValue>) -> JSResult<Promise> {
        let reason = reason.0.unwrap_or_else(|| JSValue::undefined(&ctx));
        self.cancel_with(&ctx, reason)
    }

    /// Pumps this stream into a WritableStream. Honors `signal`, preventClose,
    /// preventAbort and preventCancel.
    #[js_method(rename = "pipeTo")]
    async fn pipe_to(
        &self,
        ctx: JSContext,
        this: This<JSObject>,
        dest: JSClassRef<WritableStream>,
        options: function::Optional<PipeToOptions>,
    ) -> JSResult<()> {
        let options = options.0.unwrap_or_default();
        let signal = options.abort_receiver()?;
        let (reader, writer) = {
            let dest = dest.borrow()?;
            self.lock_for_pipe(&ctx, &dest)?
        };
        Self::pipe(ctx, this.0, reader, writer, options, signal, None).await
    }

    /// Locks both ends of a pipe, or neither.
    fn lock_for_pipe(
        &self,
        ctx: &JSContext,
        dest: &WritableStream,
    ) -> JSResult<(ReadableStreamDefaultReader, WritableStreamDefaultWriter)> {
        let reader = self.get_reader()?;
        match dest.get_writer(ctx.clone()) {
            Ok(writer) => Ok((reader, writer)),
            Err(error) => {
                reader.release_lock()?;
                Err(error)
            }
        }
    }

    /// `_stream` is this stream's object: the pipe keeps the source reachable.
    /// `output` receives the reason the destination's readable side is canceled
    /// with.
    async fn pipe(
        ctx: JSContext,
        _stream: JSObject,
        reader: ReadableStreamDefaultReader,
        writer: WritableStreamDefaultWriter,
        options: PipeToOptions,
        mut signal: Option<AbortReceiver>,
        output: Option<oneshot::Receiver<JSValue>>,
    ) -> JSResult<()> {
        // Between two channels bytes need no JS ArrayBuffer.
        let end = match writer.take_channel() {
            Some((tx, mut done)) => {
                let end = Self::pump_channel(&ctx, &reader, &tx, &mut signal).await;
                let end = end.unwrap_or_else(|| {
                    let reason = output.and_then(|mut output| output.try_recv().ok());
                    PipeEnd::Stopped(
                        reason.unwrap_or_else(|| writer.failure(&mut done).into_catch_value(&ctx)),
                    )
                });
                writer.restore_channel(tx, done);
                end
            }
            None => Self::pump_script(&ctx, &reader, &writer, &mut signal).await,
        };

        let prevent_abort = options.prevent_abort.unwrap_or(false);
        let result = match end {
            PipeEnd::Done if options.prevent_close.unwrap_or(false) => Ok(()),
            PipeEnd::Done => writer.close(ctx.clone()).await,
            PipeEnd::SourceFailed(error) => {
                if !prevent_abort {
                    let _ = writer.abort(ctx.clone()).await;
                }
                Err(error)
            }
            PipeEnd::Stopped(reason) => {
                // Neither side waits for the other: a source's `cancel` may
                // take long, and the destination has to be let go of.
                let cancel = async {
                    if !options.prevent_cancel.unwrap_or(false) {
                        let _ = reader.cancel_with(ctx.clone(), reason.clone()).await;
                    }
                };
                let abort = async {
                    if !prevent_abort {
                        let _ = writer.abort(ctx.clone()).await;
                    }
                };
                tokio::join!(cancel, abort);
                Err(RongJSError::from_thrown_value(reason))
            }
        };
        let _ = reader.release_lock();
        let _ = writer.release_lock().await;
        result
    }

    /// `None` when the destination takes no more.
    async fn pump_channel(
        ctx: &JSContext,
        reader: &ReadableStreamDefaultReader,
        tx: &mpsc::Sender<Bytes>,
        signal: &mut Option<AbortReceiver>,
    ) -> Option<PipeEnd> {
        loop {
            // Room first, so that a chunk is taken only when it can be passed on.
            let next = async {
                let permit = tx.reserve().await.ok()?;
                Some((permit, reader.next_chunk().await))
            };
            let next = tokio::select! {
                biased;
                reason = aborted(signal, ctx) => return Some(PipeEnd::Stopped(reason)),
                // The consumer may stop while the source has nothing to send.
                _ = tx.closed() => None,
                next = next => next,
            };
            match next {
                Some((permit, Some(Ok(bytes)))) => permit.send(bytes),
                Some((_, Some(Err(error)))) => {
                    let error = HostError::new(rong::error::E_STREAM, error);
                    return Some(PipeEnd::SourceFailed(error.into()));
                }
                Some((_, None)) => return Some(PipeEnd::Done),
                None => return None,
            }
        }
    }

    async fn pump_script(
        ctx: &JSContext,
        reader: &ReadableStreamDefaultReader,
        writer: &WritableStreamDefaultWriter,
        signal: &mut Option<AbortReceiver>,
    ) -> PipeEnd {
        loop {
            let next = tokio::select! {
                biased;
                reason = aborted(signal, ctx) => return PipeEnd::Stopped(reason),
                next = reader.next_chunk() => next,
            };
            let chunk = match next {
                Some(Ok(bytes)) => JSArrayBuffer::from_bytes_owned(ctx, bytes.to_vec()),
                Some(Err(error)) => Err(HostError::new(rong::error::E_STREAM, error).into()),
                None => return PipeEnd::Done,
            };
            let chunk = match chunk {
                Ok(chunk) => chunk.into_js_value(ctx),
                Err(error) => return PipeEnd::SourceFailed(error),
            };
            if let Err(error) = writer.write(chunk).await {
                return PipeEnd::Stopped(error.into_catch_value(ctx));
            }
        }
    }

    #[js_method(rename = "pipeThrough")]
    fn pipe_through(
        &self,
        ctx: JSContext,
        this: This<JSObject>,
        transform: JSObject,
        options: function::Optional<PipeToOptions>,
    ) -> JSResult<JSObject> {
        let readable = transform.get::<_, JSObject>("readable").map_err(|_| {
            HostError::new(
                rong::error::E_TYPE,
                "pipeThrough expects an object with readable and writable",
            )
            .with_name("TypeError")
        })?;
        if readable.borrow::<ReadableStream>().is_err() {
            return Err(HostError::new(
                rong::error::E_TYPE,
                "transform.readable must be a ReadableStream",
            )
            .with_name("TypeError")
            .into());
        }

        let writable = transform
            .get::<_, JSClassRef<WritableStream>>("writable")
            .map_err(|_| {
                HostError::new(
                    rong::error::E_TYPE,
                    "pipeThrough expects an object with readable and writable",
                )
                .with_name("TypeError")
            })?;

        let options = options.0.unwrap_or_default();
        let signal = options.abort_receiver()?;
        let (reader, writer) = {
            let writable = writable.borrow()?;
            self.lock_for_pipe(&ctx, &writable)?
        };
        let output = readable.borrow::<ReadableStream>()?.source.follow();
        let pipe_ctx = ctx.clone();
        ctx.spawn_task(async move {
            let _ = Self::pipe(
                pipe_ctx,
                this.0,
                reader,
                writer,
                options,
                signal,
                Some(output),
            )
            .await;
        });

        Ok(readable)
    }

    /// Split this ReadableStream into two identical branches.
    /// The original stream becomes locked/disturbed; consumers must use the returned branches.
    #[js_method]
    fn tee(&self, ctx: JSContext, this: This<JSObject>) -> JSResult<JSArray> {
        // Take ownership of the underlying receiver. If none, the stream is locked.
        let rx = self.lock()?;

        // Create two branches and a task to fan out chunks
        self.source.expect_reads();
        let (tx1, rx1) = mpsc::channel::<StreamChunk>(16);
        let (tx2, rx2) = mpsc::channel::<StreamChunk>(16);
        let (abandon, abandoned) = oneshot::channel::<StreamReceiver>();

        rong::spawn_local(async move {
            let mut src = rx;
            let mut tx1 = Some(tx1);
            let mut tx2 = Some(tx2);
            loop {
                let item = tokio::select! {
                    biased;
                    _ = async { tokio::join!(gone(&tx1), gone(&tx2)) } => {
                        let _ = abandon.send(src);
                        break;
                    }
                    item = src.recv() => item,
                };
                let Some(item) = item else { break };
                match item {
                    Ok(bytes) => {
                        // Clone bytes for each branch (Bytes is cheap to clone)
                        if let Some(t1) = tx1.as_mut()
                            && t1.send(Ok(bytes.clone())).await.is_err()
                        {
                            tx1 = None;
                        }
                        if let Some(t2) = tx2.as_mut()
                            && t2.send(Ok(bytes)).await.is_err()
                        {
                            tx2 = None;
                        }
                    }
                    Err(e) => {
                        if let Some(t1) = tx1.as_mut() {
                            let _ = t1.send(Err(e.clone())).await;
                        }
                        if let Some(t2) = tx2.as_mut() {
                            let _ = t2.send(Err(e)).await;
                        }
                        break;
                    }
                }
            }
            // Dropping tx1/tx2 closes the branches
        });

        // Wrap the two receivers as ReadableStream instances
        let b1 = JSReadableStream::from_receiver(&ctx, rx1)?.into_object();
        let b2 = JSReadableStream::from_receiver(&ctx, rx2)?.into_object();
        let reasons = [
            b1.borrow::<ReadableStream>()?.source.follow(),
            b2.borrow::<ReadableStream>()?.source.follow(),
        ];

        // Once neither branch is read any more the source is canceled, with the
        // reasons of both. The task keeps this stream, and so its source.
        let source = self.source.clone();
        let task_ctx = ctx.clone();
        ctx.spawn_task(async move {
            let _stream = this.0;
            let Ok(rx) = abandoned.await else { return };
            let Ok(both) = JSArray::new(&task_ctx) else {
                return;
            };
            for (index, mut reason) in reasons.into_iter().enumerate() {
                let reason = reason
                    .try_recv()
                    .unwrap_or_else(|_| JSValue::undefined(&task_ctx));
                let _ = both.set(index as u32, reason);
            }
            let reason = both.into_js_value(&task_ctx);
            let _ = source.cancel(task_ctx, reason, rx.is_empty()).await;
        });

        let arr = JSArray::new(&ctx)?;
        arr.set(0, b1)?;
        arr.set(1, b2)?;
        Ok(arr)
    }
}

/// Waits until a tee branch is no longer read.
async fn gone(branch: &Option<mpsc::Sender<StreamChunk>>) {
    if let Some(branch) = branch {
        branch.closed().await;
    }
}

#[js_class]
impl ReadableStreamDefaultReader {
    #[js_method(constructor, private)]
    fn new() -> JSResult<Self> {
        rong::illegal_constructor("Illegal constructor")
    }

    #[js_method(adopt)]
    fn adopt(&self, owner: &JSObject) -> JSResult<()> {
        if let Some(stream) = self.stream.borrow().as_ref() {
            stream.adopt(owner)?;
        }
        Ok(())
    }

    #[js_method]
    pub async fn read(&self, ctx: JSContext) -> JSResult<JSObject> {
        let mut state = self.state.subscribe();
        let ended = async {
            match state.wait_for(|state| *state != ReaderState::Reading).await {
                Ok(state) => *state,
                Err(_) => ReaderState::Canceled,
            }
        };
        let next = tokio::select! {
            biased;
            state = ended => match state {
                ReaderState::Released => return Err(released_error()),
                _ => None,
            },
            next = self.next_chunk() => next,
        };

        match next {
            Some(Ok(bytes)) => {
                let out = JSObject::new(&ctx);
                out.set("done", false)?;
                let ab = JSArrayBuffer::from_bytes_owned(&ctx, bytes.to_vec())?;
                out.set("value", ab)?;
                Ok(out)
            }
            Some(Err(e)) => Err(HostError::new(rong::error::E_STREAM, e).into()),
            None => {
                // closed
                let out = JSObject::new(&ctx);
                out.set("done", true)?;
                Ok(out)
            }
        }
    }

    #[js_method(rename = "releaseLock")]
    pub fn release_lock(&self) -> JSResult<()> {
        if self.state.send_replace(ReaderState::Released) == ReaderState::Released {
            return Ok(());
        }
        self.locked.set(false);
        // Return the receiver to the stream so another reader can be acquired.
        // A stream that has ended has none, as one that was canceled.
        if let Some(rx) = self.take_channel()
            && !self.source.ended.get()
            && let Ok(mut slot) = self.slot.lock()
        {
            *slot = Some(rx);
        }
        Ok(())
    }

    #[js_method]
    fn cancel(&self, ctx: JSContext, reason: function::Optional<JSValue>) -> JSResult<Promise> {
        if self.is_released() {
            return Promise::settled::<()>(&ctx, Err(released_error()));
        }
        let reason = reason.0.unwrap_or_else(|| JSValue::undefined(&ctx));
        start_now(&ctx, self.cancel_with(ctx.clone(), reason))
    }
}

impl ReadableStreamDefaultReader {
    fn is_released(&self) -> bool {
        *self.state.borrow() == ReaderState::Released
    }

    fn take_channel(&self) -> Option<StreamReceiver> {
        self.rx.lock().ok()?.take()
    }

    /// The next chunk, `None` at the end. The receiver stays in its slot while
    /// this waits, so `cancel` and `releaseLock` find it there, and a read that
    /// is dropped half way loses nothing.
    async fn next_chunk(&self) -> Option<StreamChunk> {
        let _reading = Reading::new(&self.source);
        let _turn = self.turn.lock().await;
        let next = poll_fn(|cx| {
            let Ok(mut rx) = self.rx.lock() else {
                return Poll::Ready(None);
            };
            match rx.as_mut() {
                Some(rx) => rx.poll_recv(cx),
                None => Poll::Ready(None),
            }
        })
        .await;
        if !matches!(next, Some(Ok(_))) && !self.is_released() {
            self.source.end(&next);
        }
        next
    }

    /// Stops the stream at once; the future is for the source's `cancel`.
    fn cancel_with(
        &self,
        ctx: JSContext,
        reason: JSValue,
    ) -> impl Future<Output = JSResult<()>> + use<> {
        self.state.send_replace(ReaderState::Canceled);
        let drained = self.take_channel().is_none_or(|rx| rx.is_empty());
        self.source.clone().cancel(ctx, reason, drained)
    }
}

#[js_class]
impl ReadableStreamDefaultController {
    #[js_method(constructor, private)]
    fn new() -> JSResult<Self> {
        rong::illegal_constructor("Illegal constructor")
    }

    /// How many more chunks the stream wants ready, in the units of its
    /// strategy. A source should wait when there is no room.
    #[js_method(getter, rename = "desiredSize")]
    fn desired_size(&self) -> Option<f64> {
        self.feed.source.desired_size()
    }

    #[js_method]
    fn enqueue(&self, ctx: JSContext, chunk: JSValue) -> JSResult<()> {
        let bytes = chunk_bytes(&chunk)?;
        if !self.feed.is_open() {
            return Err(closed_error());
        }
        match self.measure(&ctx, chunk) {
            Ok(size) => self.feed.send(bytes, size),
            Err(error) => {
                let reason = error.into_catch_value(&ctx);
                self.feed.fail(Some(reason.clone()));
                Err(RongJSError::from_thrown_value(reason))
            }
        }
    }

    #[js_method]
    fn close(&self) -> JSResult<()> {
        let mut slot = self
            .feed
            .tx
            .lock()
            .map_err(|_| HostError::new(rong::error::E_INTERNAL, "Stream is poisoned"))?;
        *slot = None;
        self.feed.source.closing.set(true);
        Ok(())
    }

    #[js_method]
    fn error(&self, reason: function::Optional<JSValue>) {
        self.feed.fail(reason.0);
    }
}

impl ReadableStreamDefaultController {
    /// What the strategy makes of `chunk`.
    fn measure(&self, ctx: &JSContext, chunk: JSValue) -> JSResult<f64> {
        let size = self.size.borrow().clone();
        let Some(size) = size.map(|size| size.get(ctx)).transpose()?.flatten() else {
            return Ok(1.0);
        };
        let size = size.call::<_, f64>(None, (chunk,))?;
        if size.is_finite() && size >= 0.0 {
            return Ok(size);
        }
        Err(HostError::new(
            rong::error::E_OUT_OF_RANGE,
            "The size of a chunk must be a finite number that is not negative",
        )
        .with_name("RangeError")
        .into())
    }
}

/// The bytes of a TypedArray or ArrayBuffer.
fn chunk_bytes(chunk: &JSValue) -> JSResult<Bytes> {
    let invalid = |message: &str| -> RongJSError {
        HostError::new(rong::error::E_INVALID_ARG, message)
            .with_name("TypeError")
            .into()
    };
    let Some(object) = chunk.clone().into_object() else {
        return Err(invalid("enqueue expects a TypedArray or ArrayBuffer"));
    };
    if let Some(array) = AnyJSTypedArray::from_object(object.clone()) {
        return match array.as_bytes() {
            Some(bytes) => Ok(Bytes::copy_from_slice(bytes)),
            None => Err(invalid("Invalid TypedArray")),
        };
    }
    match JSArrayBuffer::from_object(object) {
        Some(buffer) => Ok(Bytes::copy_from_slice(buffer.as_bytes())),
        None => Err(invalid("enqueue expects Uint8Array or ArrayBuffer")),
    }
}

/// Take the underlying receiver from a ReadableStream. This consumes the stream's
/// readable side and returns the channel for Rust consumers. Dropping the
/// receiver before the source has closed calls the source's `cancel`.
pub fn readable_stream_take_receiver(rs: &ReadableStream) -> Option<StreamReceiver> {
    let rx = rs.take_receiver()?;
    rs.source.pin();
    rs.source.expect_reads();
    Some(rx)
}

/// Check if a ReadableStream is locked (a reader has been acquired)
pub fn readable_stream_is_locked(rs: &ReadableStream) -> bool {
    let Ok(guard) = rs.rx_slot.lock() else {
        return true;
    };
    if guard.is_some() {
        return false;
    }
    rs.initializer
        .try_borrow()
        .map(|initializer| initializer.is_none())
        .unwrap_or(true)
}

// Install instance-level async iterator: stream implements next() and [Symbol.asyncIterator]
fn install_instance_async_iter(ctx: &JSContext, obj: &JSObject) -> JSResult<()> {
    // Custom next() that borrows `this` to access ReadableStream's internal rx_slot
    let next_fn = JSFunc::new(
        ctx,
        move |ctx: JSContext, this: This<JSObject>| async move {
            let (rx_slot, locked, source) = match (*this).borrow::<ReadableStream>() {
                Ok(rs) => (rs.rx_slot.clone(), rs.locked.clone(), rs.source.clone()),
                Err(_) => {
                    return Err(HostError::new(rong::error::E_TYPE, "Not ReadableStream")
                        .with_name("TypeError")
                        .into());
                }
            };

            let mut rx = {
                let mut guard = rx_slot
                    .lock()
                    .map_err(|_| HostError::new(rong::error::E_INTERNAL, "Stream is poisoned"))?;
                guard.take()
            };

            let Some(mut rx) = rx.take() else {
                let out = JSObject::new(&ctx);
                out.set("done", true).ok();
                out.set("value", JSValue::undefined(&ctx)).ok();
                return Ok(out);
            };

            locked.set(true);
            let reading = Reading::new(&source);
            let item = rx.recv().await;
            drop(reading);
            locked.set(false);
            if !matches!(item, Some(Ok(_))) {
                source.end(&item);
            }
            match item {
                Some(Ok(bytes)) => {
                    if let Ok(mut slot) = rx_slot.lock()
                        && slot.is_none()
                    {
                        *slot = Some(rx);
                    }
                    let out = JSObject::new(&ctx);
                    out.set("done", false).ok();
                    if let Ok(ab) = JSArrayBuffer::from_bytes(&ctx, &bytes) {
                        out.set("value", ab).ok();
                    }
                    Ok(out)
                }
                Some(Err(e)) => Err(HostError::new(rong::error::E_STREAM, e).into()),
                None => {
                    let out = JSObject::new(&ctx);
                    out.set("done", true).ok();
                    out.set("value", JSValue::undefined(&ctx)).ok();
                    Ok(out)
                }
            }
        },
    )?;
    obj.set("next", next_fn)?;

    // Leaving a `for await` loop early cancels the stream. The source is told
    // before this returns: QuickJS does not wait for the promise when the loop
    // was left by an exception.
    let return_fn = JSFunc::new(
        ctx,
        move |ctx: JSContext, this: This<JSObject>, value: function::Optional<JSValue>| {
            let value = value.0.unwrap_or_else(|| JSValue::undefined(&ctx));
            let canceled = (*this)
                .borrow::<ReadableStream>()?
                .cancel_with(&ctx, value.clone())?;
            let result_ctx = ctx.clone();
            Promise::from_future(&ctx, None, async move {
                canceled.into_future::<JSValue>().await?;
                let out = JSObject::new(&result_ctx);
                out.set("done", true)?;
                out.set("value", value)?;
                Ok::<_, RongJSError>(out)
            })
        },
    )?;
    obj.set("return", return_fn)?;

    rong::install_async_iterator_symbol(ctx, obj)
}

// Wrapper helper for clearer semantics
#[derive(Clone)]
pub struct JSReadableStream(pub JSObject);

impl JSReadableStream {
    pub fn new(ctx: &JSContext, stream: ReadableStream) -> JSResult<Self> {
        let obj = rong::Class::lookup::<ReadableStream>(ctx)?.instance(stream);
        install_instance_async_iter(ctx, &obj)?;
        Ok(Self(obj))
    }

    pub fn from_receiver(ctx: &JSContext, rx: StreamReceiver) -> JSResult<Self> {
        let stream = ReadableStream::from_receiver(rx);
        Self::new(ctx, stream)
    }

    /// Construct a ReadableStream from a shared receiver slot.
    /// The slot is an Arc<Mutex<Option<Receiver>>> managed by another owner.
    /// This does not consume the channel until the stream is locked via getReader/iteration.
    pub fn from_shared_receiver(ctx: &JSContext, slot: SharedReceiverSlot) -> JSResult<Self> {
        Self::new(ctx, ReadableStream::from_slot(slot))
    }

    pub fn from_async_reader<R>(ctx: &JSContext, reader: R, chunk_size: usize) -> JSResult<Self>
    where
        R: AsyncRead + Unpin + Send + 'static,
    {
        let registry = ctx
            .runtime()
            .get_or_init_service::<AsyncReaderTaskRegistry>()
            .clone();
        let stream = ReadableStream::from_lazy_receiver(move || {
            let (tx, rx) = mpsc::channel::<StreamChunk>(16);
            let mut reader = reader;
            let task = rong::spawn_local(async move {
                let mut buf = BytesMut::with_capacity(chunk_size.max(1));
                loop {
                    buf.clear();
                    match tokio::io::AsyncReadExt::read_buf(&mut reader, &mut buf).await {
                        Ok(0) => break,
                        Ok(_) => {
                            if tx.send(Ok(buf.split().freeze())).await.is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e.to_string())).await;
                            break;
                        }
                    }
                }
            });
            registry.track(task);
            rx
        });
        Self::new(ctx, stream)
    }

    pub fn into_object(self) -> JSObject {
        self.0
    }

    pub fn object(&self) -> JSObject {
        self.0.clone()
    }
}

pub fn init(ctx: &JSContext) -> JSResult<()> {
    ctx.register_class::<ReadableStream>()?;
    ctx.register_hidden_class::<ReadableStreamDefaultReader>()?;
    ctx.register_hidden_class::<ReadableStreamDefaultController>()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rong_test::*;

    #[test]
    fn lazy_stream_can_be_consumed_before_a_reader_is_created() {
        let stream = ReadableStream::from_lazy_receiver(|| {
            let (_tx, rx) = mpsc::channel(1);
            rx
        });

        assert!(!readable_stream_is_locked(&stream));
        assert!(readable_stream_take_receiver(&stream).is_some());
        assert!(readable_stream_is_locked(&stream));
    }

    fn run_stream_suite(unit: &str) {
        let unit = unit.to_string();
        async_run!(|ctx: JSContext| async move {
            rong_assert::init(&ctx)?;
            rong_abort::init(&ctx)?;
            rong_console::init(&ctx)?;
            rong_encoding::init(&ctx)?;
            rong_timer::init(&ctx)?;
            crate::init(&ctx)?;

            let passed = UnitJSRunner::load_script(&ctx, &unit).await?.run().await?;
            assert!(passed);
            Ok(())
        });
    }

    #[test]
    fn test_stream_js() {
        run_stream_suite("stream.js");
    }

    #[test]
    fn test_stream_compression_js() {
        run_stream_suite("stream_compression.js");
    }
}
