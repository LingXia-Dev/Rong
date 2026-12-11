//! Timers for RongJS: the standard `setTimeout`, `setInterval`, their `clear*` and
//! `queueMicrotask` on the global object, and Bun-style `Rong.sleep` / `Rong.sleepSync`.
//!
//! One queue per context orders timers by due time, then by creation, as HTML does. Something
//! drives the queue: by default rong's own driver sleeps on the context's task executor until the
//! next timer is due; a host with its own event loop passes a [`TimerHost`] in [`TimerOptions`]
//! and calls [`TimerRegistry::run_due`] when told to wake. The host also tags each timer with an
//! owner, so it can clear one owner's timers or throttle them, and a [`TaskHost`] runs each
//! callback inside the host's own task discipline.
//!
//! One deviation from HTML, on purpose: a string handler is a `TypeError`, as nothing is compiled
//! from a string. HTML's nesting clamp is the host's choice ([`TimerHost::nesting_clamp`]).

use rong::{
    DefaultTaskHost, HostError, JSContext, JSContextService, JSEngineContext, JSFunc, JSObject,
    JSResult, JSValue, Promise, RongJSError,
    function::{Optional, Rest},
};
pub use rong::{MonotonicTime, TaskHost, TaskKind, TaskOrigin, TimeOrigin};

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{Notify, watch};

mod sleep;

/// Who a timer belongs to, as its host decided when it was created. A host clears one owner's
/// timers with [`TimerRegistry::clear_owner`] and throttles them through [`TimerHost::earliest`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TimerOwner(pub u64);

impl TimerOwner {
    /// The context itself: timers made where the host names no other owner. They last until the
    /// context shuts down.
    pub const CONTEXT: Self = Self(0);
}

/// What rules a timer follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TimerClass {
    /// Script's timers: ids `clearTimeout` reaches, the host's nesting clamp and throttling.
    Standard,
    /// The host's own waits: ids of their own that script cannot reach, never clamped or
    /// throttled; gone only when cancelled, when their owner is cleared, or at shutdown.
    Host,
}

/// The host side of a context's timer queue. `now` is the clock every due time is on.
pub trait TimerHost: 'static {
    fn now(&self) -> MonotonicTime;

    /// The earliest time a timer may run changed: `None` when nothing is pending. The host
    /// arranges to call [`TimerRegistry::run_due`] then.
    fn wake_at(&self, due: Option<MonotonicTime>);

    /// The owner of a standard timer script creates now.
    fn current_owner(&self) -> TimerOwner {
        TimerOwner::CONTEXT
    }

    /// When a standard timer of `owner` due at `due` may run, to throttle or defer it; a time
    /// before `due` counts as `due`. Asked again after [`TimerRegistry::policy_changed`].
    fn earliest(&self, owner: TimerOwner, due: MonotonicTime) -> MonotonicTime {
        let _ = owner;
        due
    }

    /// Whether HTML's nesting clamp applies: past five nested levels a standard timer waits at
    /// least 4 ms. Browser policy, off unless the host asks: `await` loops on `setTimeout(r, 0)`
    /// stay fast without it.
    fn nesting_clamp(&self) -> bool {
        false
    }
}

/// How [`init_with`] sets the queue up.
#[derive(Clone, Default)]
pub struct TimerOptions {
    /// Drives the queue; `None`: rong's driver on the context's task executor.
    pub host: Option<Rc<dyn TimerHost>>,
    /// Runs each callback and hears what they throw; `None`: [`DefaultTaskHost`].
    pub tasks: Option<Rc<dyn TaskHost<JSEngineContext>>>,
}

/// A timer scheduled through [`TimerRegistry::schedule`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TimerHandle {
    class: TimerClass,
    id: u32,
}

impl TimerHandle {
    pub fn class(&self) -> TimerClass {
        self.class
    }

    /// The id: for a standard timer, the one `clearTimeout` takes.
    pub fn id(&self) -> u32 {
        self.id
    }
}

/// A timer to schedule from Rust.
pub struct TimerSpec {
    pub class: TimerClass,
    pub owner: TimerOwner,
    pub delay: Duration,
    pub repeat: bool,
    pub callback: JSFunc,
    pub args: Vec<JSValue>,
}

/// HTML's nesting level past which a short timeout is raised to [`CLAMP`].
const NESTING_LIMIT: u32 = 5;
const CLAMP: Duration = Duration::from_millis(4);
/// The shortest period between an interval's runs where the host keeps the clamp off.
const INTERVAL_FLOOR: Duration = Duration::from_millis(1);
/// Standard ids are positive `long`s, as HTML hands them out.
const MAX_ID: u32 = i32::MAX as u32;

type Key = (MonotonicTime, u64);

struct Entry {
    owner: TimerOwner,
    /// Where it sits in the queue; `None` while an interval's callback runs.
    key: Option<Key>,
    nesting: u32,
    period: Option<Duration>,
    callback: JSFunc,
    args: Vec<JSValue>,
}

#[derive(Default)]
struct Queue {
    entries: HashMap<(TimerClass, u32), Entry>,
    order: BTreeMap<Key, (TimerClass, u32)>,
    next_standard: u32,
    next_host: u32,
    seq: u64,
    published: Option<Option<MonotonicTime>>,
    closed: bool,
}

impl Queue {
    fn allocate(&mut self, class: TimerClass) -> u32 {
        let next = match class {
            TimerClass::Standard => &mut self.next_standard,
            TimerClass::Host => &mut self.next_host,
        };
        loop {
            let id = if *next == 0 || *next > MAX_ID {
                1
            } else {
                *next
            };
            *next = if id == MAX_ID { 1 } else { id + 1 };
            if !self.entries.contains_key(&(class, id)) {
                return id;
            }
        }
    }

    fn place(&mut self, slot: (TimerClass, u32), due: MonotonicTime) -> Key {
        let key = (due, self.seq);
        self.seq += 1;
        self.order.insert(key, slot);
        key
    }

    fn remove(&mut self, slot: (TimerClass, u32)) -> Option<Entry> {
        let entry = self.entries.remove(&slot)?;
        if let Some(key) = entry.key {
            self.order.remove(&key);
        }
        Some(entry)
    }
}

/// A context's timer queue. It is a context service: it shuts down with the context, before the
/// context's values go, so callbacks it holds never keep the context alive.
#[derive(Clone)]
pub struct TimerRegistry {
    inner: Rc<Inner>,
}

struct Inner {
    queue: RefCell<Queue>,
    host: Rc<dyn TimerHost>,
    tasks: Rc<dyn TaskHost<JSEngineContext>>,
    /// The nesting level of the standard timer whose callback runs now.
    running: Cell<Option<u32>>,
    in_run: Cell<bool>,
    /// `Rong.sleep` waits, cancelled at shutdown.
    sleeps: Mutex<HashMap<u32, TimerCancellation>>,
    next_sleep: Cell<u32>,
    driven_by_rong: bool,
}

impl JSContextService for TimerRegistry {
    fn on_shutdown(&self) {
        self.shutdown();
    }
}

impl TimerRegistry {
    /// The context's queue, once [`init`] or [`init_with`] made it.
    pub fn get(ctx: &JSContext) -> Option<Self> {
        ctx.get_service::<Self>().cloned()
    }

    fn create(ctx: &JSContext, options: TimerOptions) -> Self {
        let tasks = options
            .tasks
            .unwrap_or_else(|| Rc::new(DefaultTaskHost) as Rc<dyn TaskHost<JSEngineContext>>);
        let (host, driver) = match options.host {
            Some(host) => (host, None),
            None => {
                let driver = Rc::new(Driver {
                    origin: ctx.runtime().time_origin(),
                    due: Cell::new(None),
                    notify: Notify::new(),
                });
                (Rc::clone(&driver) as Rc<dyn TimerHost>, Some(driver))
            }
        };
        let registry = Self {
            inner: Rc::new(Inner {
                queue: RefCell::new(Queue::default()),
                host,
                tasks,
                running: Cell::new(None),
                in_run: Cell::new(false),
                sleeps: Mutex::new(HashMap::new()),
                next_sleep: Cell::new(0),
                driven_by_rong: driver.is_some(),
            }),
        };
        ctx.set_service(registry.clone());
        if let Some(driver) = driver {
            driver.start(ctx, registry.clone());
        }
        registry
    }

    /// Schedules `spec`. A standard timer made inside a standard timer's callback takes HTML's
    /// nesting clamp.
    pub fn schedule(&self, spec: TimerSpec) -> TimerHandle {
        let now = self.inner.host.now();
        let mut queue = self.inner.queue.borrow_mut();
        if queue.closed {
            return TimerHandle {
                class: spec.class,
                id: 0,
            };
        }
        let nesting = match spec.class {
            TimerClass::Standard => self.inner.running.get().unwrap_or(0),
            TimerClass::Host => 0,
        };
        let delay = self.clamp(spec.class, nesting, spec.delay);
        let id = queue.allocate(spec.class);
        let slot = (spec.class, id);
        let key = queue.place(slot, now.saturating_add(delay));
        queue.entries.insert(
            slot,
            Entry {
                owner: spec.owner,
                key: Some(key),
                nesting: nesting + 1,
                period: spec.repeat.then_some(spec.delay),
                callback: spec.callback,
                args: spec.args,
            },
        );
        drop(queue);
        self.publish();
        TimerHandle {
            class: spec.class,
            id,
        }
    }

    /// Cancels a timer; one already gone is left alone.
    pub fn cancel(&self, handle: TimerHandle) {
        let removed = self
            .inner
            .queue
            .borrow_mut()
            .remove((handle.class, handle.id));
        drop(removed);
        self.publish();
    }

    /// Cancels every timer of `owner`, of both classes.
    pub fn clear_owner(&self, owner: TimerOwner) {
        let removed: Vec<Entry> = {
            let mut queue = self.inner.queue.borrow_mut();
            let slots: Vec<_> = queue
                .entries
                .iter()
                .filter(|(_, entry)| entry.owner == owner)
                .map(|(slot, _)| *slot)
                .collect();
            slots
                .into_iter()
                .filter_map(|slot| queue.remove(slot))
                .collect()
        };
        drop(removed);
        self.publish();
    }

    /// The host's throttling changed: when timers may run is asked again.
    pub fn policy_changed(&self) {
        self.publish();
    }

    /// The earliest time a timer may run, after the host's throttling; `None` when none waits.
    pub fn next_due(&self) -> Option<MonotonicTime> {
        let queue = self.inner.queue.borrow();
        let mut best: Option<MonotonicTime> = None;
        for (key, slot) in &queue.order {
            // A timer never runs before its own due, so once dues reach the best found, no later
            // entry can beat it: called on every `setTimeout`, this must not scan the whole queue.
            if best.is_some_and(|best| key.0 >= best) {
                break;
            }
            let at = self.effective(key.0, *slot, &queue);
            best = Some(best.map_or(at, |best| best.min(at)));
        }
        best
    }

    /// How many timers are pending, of both classes.
    pub fn len(&self) -> usize {
        self.inner.queue.borrow().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Runs every timer that may run by the host's `now`, in due order, each as a task of the
    /// host. Timers made by these callbacks, even ones due already, wait for the next call; one
    /// cleared by an earlier callback does not run. A call from inside a callback does nothing.
    /// Answers how many ran.
    pub fn run_due(&self, ctx: &JSContext) -> usize {
        if self.inner.in_run.replace(true) {
            return 0;
        }
        let _reset = ResetOnDrop(&self.inner.in_run);
        let now = self.inner.host.now();
        let batch: Vec<(Key, (TimerClass, u32))> = {
            let queue = self.inner.queue.borrow();
            queue
                .order
                .iter()
                .take_while(|(key, _)| key.0 <= now)
                .filter(|(key, slot)| self.effective(key.0, **slot, &queue) <= now)
                .map(|(key, slot)| (*key, *slot))
                .collect()
        };
        let mut ran = 0;
        for (key, slot) in batch {
            let (callback, args, origin, nesting, period) = {
                let mut queue = self.inner.queue.borrow_mut();
                let Some(entry) = queue.entries.get_mut(&slot) else {
                    continue;
                };
                if entry.key != Some(key) {
                    continue;
                }
                entry.key = None;
                let taken = (
                    entry.callback.clone(),
                    entry.args.clone(),
                    TaskOrigin {
                        kind: TaskKind::Timer,
                        owner: entry.owner.0,
                    },
                    entry.nesting,
                    entry.period,
                );
                queue.order.remove(&key);
                if taken.4.is_none() {
                    queue.entries.remove(&slot);
                }
                taken
            };
            ran += 1;
            let outer = self
                .inner
                .running
                .replace((slot.0 == TimerClass::Standard).then_some(nesting));
            let result = self.inner.tasks.run_task(ctx, origin, &mut || {
                callback
                    .call::<_, JSValue>(None, (args.clone(),))
                    .map(|_| ())
            });
            self.inner.running.set(outer);
            if let Err(error) = result {
                self.inner.tasks.report(ctx, origin, error);
            }
            if let Some(period) = period {
                self.reschedule(slot, period);
            }
        }
        drop(_reset);
        self.publish();
        ran
    }

    /// HTML's clamp, where the host asks for it: past five nested levels a standard timer waits
    /// at least 4 ms.
    fn clamp(&self, class: TimerClass, nesting: u32, delay: Duration) -> Duration {
        if class == TimerClass::Standard
            && nesting > NESTING_LIMIT
            && delay < CLAMP
            && self.inner.host.nesting_clamp()
        {
            CLAMP
        } else {
            delay
        }
    }

    /// An interval whose callback ran: back in the queue unless it was cleared meanwhile, due a
    /// period after its callback ended, as HTML runs the timer initialization steps again.
    fn reschedule(&self, slot: (TimerClass, u32), period: Duration) {
        let now = self.inner.host.now();
        let mut queue = self.inner.queue.borrow_mut();
        let Some(entry) = queue.entries.get(&slot) else {
            return;
        };
        let nesting = entry.nesting;
        let mut wait = self.clamp(slot.0, nesting, period);
        // Without HTML's clamp a zero-period interval would spin the executor: at least 1 ms
        // between runs, as Node waits.
        if slot.0 == TimerClass::Standard && !self.inner.host.nesting_clamp() {
            wait = wait.max(INTERVAL_FLOOR);
        }
        let next = now.saturating_add(wait);
        let key = queue.place(slot, next);
        if let Some(entry) = queue.entries.get_mut(&slot) {
            entry.key = Some(key);
            if slot.0 == TimerClass::Standard {
                entry.nesting = nesting + 1;
            }
        }
    }

    fn effective(
        &self,
        due: MonotonicTime,
        slot: (TimerClass, u32),
        queue: &Queue,
    ) -> MonotonicTime {
        match (slot.0, queue.entries.get(&slot)) {
            (TimerClass::Standard, Some(entry)) => {
                self.inner.host.earliest(entry.owner, due).max(due)
            }
            _ => due,
        }
    }

    /// Tells the host the earliest time a timer may run when it changed; not while a batch runs.
    fn publish(&self) {
        if self.inner.in_run.get() {
            return;
        }
        let due = self.next_due();
        let changed = {
            let mut queue = self.inner.queue.borrow_mut();
            if queue.closed || queue.published == Some(due) {
                false
            } else {
                queue.published = Some(due);
                true
            }
        };
        if changed {
            self.inner.host.wake_at(due);
        }
    }

    fn shutdown(&self) {
        let dropped = {
            let mut queue = self.inner.queue.borrow_mut();
            queue.closed = true;
            queue.order.clear();
            std::mem::take(&mut queue.entries)
        };
        drop(dropped);
        self.inner.host.wake_at(None);
        let sleeps = lock_poison(&self.inner.sleeps)
            .drain()
            .map(|(_, cancel)| cancel)
            .collect::<Vec<_>>();
        for cancel in sleeps {
            cancel.cancel();
        }
    }

    fn register_sleep(&self, cancel: TimerCancellation) -> u32 {
        let id = self.inner.next_sleep.get().wrapping_add(1);
        self.inner.next_sleep.set(id);
        lock_poison(&self.inner.sleeps).insert(id, cancel);
        id
    }

    fn cancel_sleep(&self, id: u32) {
        if let Some(cancel) = lock_poison(&self.inner.sleeps).remove(&id) {
            cancel.cancel();
        }
    }

    #[cfg(test)]
    fn set_next_id(&self, class: TimerClass, id: u32) {
        let mut queue = self.inner.queue.borrow_mut();
        match class {
            TimerClass::Standard => queue.next_standard = id,
            TimerClass::Host => queue.next_host = id,
        }
    }
}

struct ResetOnDrop<'a>(&'a Cell<bool>);

impl Drop for ResetOnDrop<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

/// rong's own driver: sleeps on the context's task executor until the next timer may run.
struct Driver {
    origin: TimeOrigin,
    due: Cell<Option<MonotonicTime>>,
    notify: Notify,
}

impl TimerHost for Driver {
    fn now(&self) -> MonotonicTime {
        self.origin.elapsed()
    }

    fn wake_at(&self, due: Option<MonotonicTime>) {
        self.due.set(due);
        self.notify.notify_one();
    }
}

impl Driver {
    fn start(self: &Rc<Self>, ctx: &JSContext, registry: TimerRegistry) {
        let driver = Rc::clone(self);
        // A non-owning handle, so the loop never keeps the context alive.
        let global = ctx.global();
        ctx.spawn_task(async move {
            loop {
                // Shut down with its context: the loop ends and lets go of the queue.
                if registry.inner.queue.borrow().closed {
                    break;
                }
                match driver.due.get() {
                    None => driver.notify.notified().await,
                    // Already due: yield to the executor's other tasks and run, paying no clock
                    // tick, so a `setTimeout(0)` chain runs at the executor's pace.
                    Some(due) if due <= driver.now() => {
                        tokio::task::yield_now().await;
                        if registry.run_due(&global.context()) == 0
                            && driver.due.get().is_some_and(|due| due <= driver.now())
                        {
                            // Nothing ran and nothing moved: never spin on it. Wait a tick
                            // for the next change instead.
                            tokio::select! {
                                _ = tokio::time::sleep(Duration::from_millis(1)) => {}
                                _ = driver.notify.notified() => {}
                            }
                        }
                    }
                    Some(due) => {
                        let at = tokio::time::Instant::from_std(driver.origin.instant(due));
                        tokio::select! {
                            _ = tokio::time::sleep_until(at) => {
                                registry.run_due(&global.context());
                            }
                            _ = driver.notify.notified() => {}
                        }
                    }
                }
            }
        });
    }
}

fn lock_poison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone)]
struct TimerCancellation {
    tx: watch::Sender<bool>,
}

impl TimerCancellation {
    fn new() -> (Self, watch::Receiver<bool>) {
        let (tx, rx) = watch::channel(false);
        (Self { tx }, rx)
    }

    fn cancel(&self) {
        self.tx.send_replace(true);
    }

    async fn cancelled(rx: &mut watch::Receiver<bool>) {
        if *rx.borrow_and_update() {
            return;
        }
        while rx.changed().await.is_ok() {
            if *rx.borrow_and_update() {
                return;
            }
        }
    }
}

/// A `Rong.sleep` wait, unregistered when it ends or is dropped.
struct SleepRegistration {
    registry: TimerRegistry,
    id: u32,
}

impl Drop for SleepRegistration {
    fn drop(&mut self) {
        self.registry.cancel_sleep(self.id);
    }
}

fn type_error(message: &str) -> RongJSError {
    HostError::new(rong::error::E_TYPE, message)
        .with_name("TypeError")
        .into()
}

/// ECMAScript ToNumber, then WebIDL's `long`: wrapped to 32 bits, NaN and infinities as 0.
fn webidl_long(ctx: &JSContext, value: JSValue) -> JSResult<i32> {
    let number = if value.is_number() {
        value.to_rust::<f64>()?
    } else {
        let to_number: JSFunc = ctx.global().get("Number")?;
        to_number.call::<_, f64>(None, (value,))?
    };
    Ok(long(number))
}

fn long(number: f64) -> i32 {
    if !number.is_finite() {
        return 0;
    }
    let wrapped = number.trunc().rem_euclid(4_294_967_296.0);
    (if wrapped >= 2_147_483_648.0 {
        wrapped - 4_294_967_296.0
    } else {
        wrapped
    }) as i32
}

fn set_timer(
    ctx: &JSContext,
    registry: &TimerRegistry,
    what: &str,
    handler: JSValue,
    timeout: Optional<JSValue>,
    args: Vec<JSValue>,
    repeat: bool,
) -> JSResult<u32> {
    if !handler.is_function() {
        return Err(type_error(&format!(
            "{what}: the handler must be a function; a string handler is not supported"
        )));
    }
    let callback: JSFunc = handler.to_rust()?;
    let ms = match timeout.0 {
        Some(value) => webidl_long(ctx, value)?.max(0),
        None => 0,
    };
    let handle = registry.schedule(TimerSpec {
        class: TimerClass::Standard,
        owner: registry.inner.host.current_owner(),
        delay: Duration::from_millis(ms as u64),
        repeat,
        callback,
        args,
    });
    Ok(handle.id)
}

fn clear_timer(ctx: &JSContext, registry: &TimerRegistry, id: Optional<JSValue>) -> JSResult<()> {
    let id = match id.0 {
        Some(value) => webidl_long(ctx, value)?,
        None => 0,
    };
    if id > 0 {
        registry.cancel(TimerHandle {
            class: TimerClass::Standard,
            id: id as u32,
        });
    }
    Ok(())
}

/// The standard `queueMicrotask`: `callback` runs as a microtask; what it throws is reported, not
/// turned into a rejection.
fn queue_microtask(ctx: &JSContext, registry: &TimerRegistry, callback: JSValue) -> JSResult<()> {
    if !callback.is_function() {
        return Err(type_error(
            "queueMicrotask: the callback must be a function",
        ));
    }
    let callback: JSFunc = callback.to_rust()?;
    let origin = TaskOrigin {
        kind: TaskKind::Microtask,
        owner: registry.inner.host.current_owner().0,
    };
    let tasks = Rc::clone(&registry.inner.tasks);
    let job = JSFunc::new(ctx, move |ctx: JSContext| {
        if let Err(error) = callback.call::<_, JSValue>(None, ()) {
            tasks.report(&ctx, origin, error);
        }
    })?;
    let promise = Promise::settled(ctx, Ok(()))?;
    let then = promise.then()?;
    then.call::<_, JSValue>(Some(promise.into_object()), (job,))?;
    Ok(())
}

/// Installs the timers with rong's own driver and task discipline.
pub fn init(ctx: &JSContext) -> JSResult<()> {
    init_with(ctx, TimerOptions::default())
}

/// Installs the timers, driven and run as `options` says. A context keeps the queue its first
/// call made; later calls install the globals again on it.
pub fn init_with(ctx: &JSContext, options: TimerOptions) -> JSResult<()> {
    let registry = match TimerRegistry::get(ctx) {
        Some(registry) => registry,
        None => TimerRegistry::create(ctx, options),
    };
    let global: JSObject = ctx.global();

    let r = registry.clone();
    global.set(
        "setTimeout",
        JSFunc::new(
            ctx,
            move |ctx: JSContext,
                  handler: JSValue,
                  timeout: Optional<JSValue>,
                  args: Rest<JSValue>| {
                set_timer(&ctx, &r, "setTimeout", handler, timeout, args.0, false)
            },
        )?
        .name("setTimeout")?,
    )?;
    let r = registry.clone();
    global.set(
        "setInterval",
        JSFunc::new(
            ctx,
            move |ctx: JSContext,
                  handler: JSValue,
                  timeout: Optional<JSValue>,
                  args: Rest<JSValue>| {
                set_timer(&ctx, &r, "setInterval", handler, timeout, args.0, true)
            },
        )?
        .name("setInterval")?,
    )?;
    // One id space: either clears either kind, as HTML has it.
    for name in ["clearTimeout", "clearInterval"] {
        let r = registry.clone();
        global.set(
            name,
            JSFunc::new(ctx, move |ctx: JSContext, id: Optional<JSValue>| {
                clear_timer(&ctx, &r, id)
            })?
            .name(name)?,
        )?;
    }
    // Also over an engine's own, so every engine reports a microtask's throw the same way.
    let r = registry.clone();
    global.set(
        "queueMicrotask",
        JSFunc::new(ctx, move |ctx: JSContext, callback: JSValue| {
            queue_microtask(&ctx, &r, callback)
        })?
        .name("queueMicrotask")?,
    )?;

    // `Rong.sleep` waits on the task executor, which only rong's own driver promises.
    if registry.inner.driven_by_rong {
        sleep::init(ctx)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
