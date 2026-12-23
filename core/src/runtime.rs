#![allow(clippy::missing_const_for_thread_local)]

use crate::function::RustFunc;
use crate::interrupt::InterruptHandle;
use crate::promise::PromiseWaiters;
use crate::rejection::RejectionQueue;
use crate::value::JSBytesData;
use crate::{
    JSArrayOps, JSContext, JSContextImpl, JSErrorFactory, JSExceptionThrower, JSObjectOps,
    JSResult, JSTypeOf, JSValueConversion, JSValueImpl,
};
use std::any::TypeId;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

/// Snapshot of a JavaScript runtime's heap and allocator memory usage.
///
/// Returned by [`JSRuntime::memory_usage`],
/// [`Worker::memory_usage`](crate::rong::Worker::memory_usage),
/// [`Rong::memory_usage`](crate::rong::Rong::memory_usage),
/// [`PinnedWorker::memory_usage`](crate::PinnedWorker::memory_usage), and
/// [`PinnedRong::memory_usage`](crate::PinnedRong::memory_usage) when the
/// active engine backend exposes heap statistics.
///
/// All byte fields are measured in **bytes**. Metrics that an engine does not
/// track separately or has not bounded are reported as `None` rather than `0`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct MemoryUsage {
    /// Bytes currently in use by live JavaScript values, objects, strings,
    /// bytecode, and runtime structures.
    ///
    /// - **QuickJS**: `JSMemoryUsage::memory_used_size` (includes `ArrayBuffer` backing bytes).
    /// - **JavaScriptCore (`source` / JSCOnly)**: `JSGetMemoryUsageStatistics` `heapSize`
    ///   (includes `extraMemorySize`; updated as `MarkedBlock`s retire or GC cycles mark live
    ///   cells, so a brand-new runtime before its first block fill or Eden GC may report `0`
    ///   while `allocated_bytes` is already positive).
    /// - **JSVM**: `JSVM_HeapStatistics::usedHeapSize`.
    pub used_bytes: u64,
    /// Total heap or allocator bytes currently reserved or allocated by the
    /// engine, including free blocks and unused heap capacity.
    ///
    /// - **QuickJS**: `Some(JSMemoryUsage::malloc_size)`.
    /// - **JavaScriptCore (`source` / JSCOnly)**: `Some(heapCapacity)`.
    /// - **JSVM**: `Some(JSVM_HeapStatistics::totalHeapSize)`.
    pub allocated_bytes: Option<u64>,
    /// Configured maximum heap or allocator limit in bytes, when bounded.
    ///
    /// - **QuickJS**: `Some(limit)` when `JS_SetMemoryLimit` is active (`> 0`), else `None`.
    /// - **JavaScriptCore (`source` / JSCOnly)**: `None`.
    /// - **JSVM**: `Some(JSVM_HeapStatistics::heapSizeLimit)` when non-zero, else `None`.
    pub limit_bytes: Option<u64>,
    /// Non-GC / external backing memory (in bytes) tracked alongside JS
    /// objects, when reported separately by the engine.
    ///
    /// Whether these bytes are already part of `used_bytes` differs per
    /// engine, so never add this field to `used_bytes` without checking:
    ///
    /// - **QuickJS**: `None`; `ArrayBuffer` bytes are counted in `used_bytes`.
    /// - **JavaScriptCore (`source` / JSCOnly)**: `Some(extraMemorySize)`,
    ///   already **inside** `used_bytes` and `allocated_bytes` (`heapSize` /
    ///   `heapCapacity`). Adding it double-counts.
    /// - **JSVM**: `Some(JSVM_HeapStatistics::externalMemory)`, **outside**
    ///   `used_bytes`; the total footprint is `used_bytes + external_bytes`.
    pub external_bytes: Option<u64>,
    /// Number of live GC / JavaScript objects on the heap, when reported by the
    /// engine.
    ///
    /// - **QuickJS**: `Some(JSMemoryUsage::obj_count)`.
    /// - **JavaScriptCore (`source` / JSCOnly)**: `Some(objectCount)`.
    /// - **JSVM**: `None`.
    pub object_count: Option<u64>,
}

impl MemoryUsage {
    /// Creates a snapshot with `used_bytes` set and optional metrics unset.
    pub const fn new(used_bytes: u64) -> Self {
        Self {
            used_bytes,
            allocated_bytes: None,
            limit_bytes: None,
            external_bytes: None,
            object_count: None,
        }
    }

    /// Sets [`Self::allocated_bytes`].
    pub const fn with_allocated_bytes(mut self, bytes: u64) -> Self {
        self.allocated_bytes = Some(bytes);
        self
    }

    /// Sets [`Self::limit_bytes`].
    pub const fn with_limit_bytes(mut self, bytes: u64) -> Self {
        self.limit_bytes = Some(bytes);
        self
    }

    /// Sets [`Self::external_bytes`].
    pub const fn with_external_bytes(mut self, bytes: u64) -> Self {
        self.external_bytes = Some(bytes);
        self
    }

    /// Sets [`Self::object_count`].
    pub const fn with_object_count(mut self, count: u64) -> Self {
        self.object_count = Some(count);
        self
    }
}

const RONG_VERSION: &str = env!("CARGO_PKG_VERSION");
const RONG_REVISION: Option<&str> = option_env!("RONG_GIT_REVISION");

// The initializer is already const, but cross-target Clippy reports
// `missing_const_for_thread_local` for the OHOS target.
thread_local! {
    static NATIVE_CALL_DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// Held while a Rust function runs on behalf of JavaScript, so JavaScript is
/// on this thread's stack until it drops.
pub(crate) struct NativeCallFrame(());

impl NativeCallFrame {
    pub(crate) fn enter() -> Self {
        NATIVE_CALL_DEPTH.with(|depth| depth.set(depth.get() + 1));
        Self(())
    }
}

impl Drop for NativeCallFrame {
    fn drop(&mut self) {
        NATIVE_CALL_DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}

/// Runs queued promise jobs once the host's call into a JavaScript function
/// has returned and no JavaScript is left on the stack, like a browser's
/// microtask checkpoint after a callback. Calls made from inside a native
/// function leave the jobs to the outermost one.
pub(crate) fn microtask_checkpoint<C: JSContextImpl>(ctx: &JSContext<C>)
where
    C::Value: JSObjectOps,
{
    if NATIVE_CALL_DEPTH.with(Cell::get) == 0 {
        let status = ctx.runtime().inner.run_pending_jobs();
        if !ctx.runtime().jobs_dropped(status) {
            crate::rejection::deliver::<C>(ctx.runtime());
        }
    }
}

/// The jobs half of [`microtask_checkpoint`]: rejections stay queued, for a
/// caller that awaits the result to attach its handlers before they are
/// delivered.
pub(crate) fn run_jobs_undelivered<C: JSContextImpl>(ctx: &JSContext<C>)
where
    C::Value: JSObjectOps,
{
    if NATIVE_CALL_DEPTH.with(Cell::get) == 0 {
        let status = ctx.runtime().inner.run_pending_jobs();
        ctx.runtime().jobs_dropped(status);
    }
}

/// [`JSRuntimeImpl::run_pending_jobs`] stopped for an interruption request and
/// dropped the jobs left in the queue.
pub const JOBS_DISCARDED: i32 = 1;

pub trait JSRuntimeImpl {
    /// The raw runtime handle type associated with this runtime.
    type RawRuntime;

    /// The JavaScript context type associated with this runtime
    type Context: JSContextImpl;

    /// Stack for the threads rong spawns to run this engine; `None` keeps
    /// Rust's default (2 MiB).
    ///
    /// # Key Notes
    /// - Only an engine that needs more should set it. QuickJS does: it
    ///   sizes its stack limit from the thread, and debug builds poll large
    ///   host futures on top of its frames.
    /// - A bigger stack is not free everywhere: JavaScriptCore on Windows
    ///   commits all of it, and walks it on every engine call made outside
    ///   JavaScript and outside a [`crate::JSContext::handle_scope`].
    const THREAD_STACK_SIZE: Option<usize> = None;

    /// Creates JavaScript runtime.
    fn new() -> Self;

    /// Converts the runtime to its raw underlying representation.
    ///
    /// # Key Notes
    /// - This provides access to the low-level, engine-specific runtime handle.
    /// - Useful for advanced use cases requiring direct interaction with the engine.
    /// - The returned value is a copy of the raw runtime handle.
    fn to_raw(&self) -> Self::RawRuntime;

    /// Runs all pending jobs in the JavaScript runtime.
    /// This includes executing any queued promise callbacks, microtasks, and other pending operations.
    ///
    /// # Key Notes
    /// - return -1 means this JSRuntime does not need to call this API
    /// - [`JOBS_DISCARDED`] means an interruption request ended the run
    fn run_pending_jobs(&self) -> i32 {
        -1
    }

    /// Runs garbage collection on the JavaScript runtime.
    ///
    /// # Key Notes
    /// - This method triggers a garbage collection cycle to reclaim unused memory.
    /// - The exact behavior depends on the underlying JavaScript engine implementation.
    /// - Use this judiciously as it may impact performance.
    fn run_gc(&self);

    /// Samples the runtime's current heap and allocator memory usage, if the
    /// underlying engine backend exposes heap statistics.
    ///
    /// May walk the whole heap (QuickJS is O(heap)); see
    /// [`JSRuntime::memory_usage`].
    fn memory_usage(&self) -> Option<MemoryUsage> {
        None
    }

    /// Runs the engine's own deferred work that is due on this thread and
    /// returns how long until it should be called again.
    ///
    /// # Key Notes
    /// - Some engines schedule work on the thread's event loop instead of
    ///   doing it inline. JavaScriptCore runs its timed garbage collection and
    ///   heap sweeping from the thread's run loop (CFRunLoop on Apple's system
    ///   framework, WTF's on source builds), which nothing else runs on a
    ///   worker thread.
    /// - `None` (the default): the engine schedules no such work, and the
    ///   caller never needs to call this again.
    /// - `Some(delay)`: call again within `delay`. `Duration::MAX` means
    ///   nothing is scheduled yet. Work can be scheduled later, even from
    ///   another thread, so callers keep calling at a bounded interval.
    /// - Rong's workers call this between tasks, never while JavaScript runs.
    fn run_engine_timers(&self) -> Option<Duration> {
        None
    }

    /// Install the shared interruption flag into the engine.
    ///
    /// Engines that can preempt running JavaScript (abort a non-yielding loop
    /// with an uncatchable error while the flag is set) install a native hook
    /// asking [`InterruptSignal::should_abort`](crate::InterruptSignal::should_abort)
    /// and return `true`. The default keeps only the
    /// cooperative layer (new evaluations are rejected while interrupted) and
    /// returns `false`.
    fn install_interrupt(&self, _signal: crate::InterruptSignal) -> bool {
        false
    }
}

pub struct JSRuntime<R: JSRuntimeImpl> {
    pub(crate) inner: Rc<R>,
    pub(crate) rejections: Rc<RejectionQueue<<R::Context as JSContextImpl>::Value>>,
    pub(crate) waiters: Rc<PromiseWaiters>,
    services: ServiceContainer,
    /// Contexts the runtime's own services keep (the `Held` store's). Each
    /// holds a handle to the runtime that is not an embedder's: the runtime
    /// shuts down when only these are left.
    internal_contexts: Rc<Cell<usize>>,
    pub(crate) engine: &'static str,
    pub(crate) interrupt: InterruptHandle,
    origin: crate::time::TimeOrigin,
}

impl<R: JSRuntimeImpl> Clone for JSRuntime<R> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            rejections: self.rejections.clone(),
            waiters: self.waiters.clone(),
            services: self.services.clone(),
            internal_contexts: self.internal_contexts.clone(),
            engine: self.engine,
            interrupt: self.interrupt.clone(),
            origin: self.origin,
        }
    }
}

impl<R: JSRuntimeImpl> JSRuntime<R> {
    /// Takes the status of a job run; whether an interruption dropped jobs.
    /// Those may have been what settles a promise Rust waits for, or what
    /// handles a rejection: the waits end, and the rejections go unreported.
    fn jobs_dropped(&self, status: i32) -> bool {
        let dropped = status == JOBS_DISCARDED;
        if dropped {
            self.rejections.withdraw_unhandled();
            self.waiters.interrupt_all();
        } else if !self.interrupt.is_interrupted() {
            self.waiters.forget_dropped();
        }
        dropped
    }
}

impl<R: JSRuntimeImpl + 'static> JSRuntime<R> {
    /// Creates a new JavaScript context instance associated with this runtime.
    ///
    /// # Key Notes
    /// - Automatically registers the Rust function class for interop capabilities.
    /// - Contexts are isolated execution environments within the same runtime.
    ///
    /// # Example
    /// ```rust,no_run
    /// use rong_core::prelude::*;
    ///
    /// fn demo<E: JSEngine + 'static>() {
    ///     let runtime = E::runtime();
    ///     let _context = runtime.context();
    /// }
    /// ```
    pub fn context(&self) -> JSContext<R::Context>
    where
        R::Context: JSContextImpl<Runtime = R>,
        <R::Context as JSContextImpl>::Value:
            JSObjectOps + JSTypeOf + JSValueConversion + JSArrayOps + 'static,
        R::Context: JSErrorFactory + JSExceptionThrower,
    {
        let ctx = JSContext::<R::Context>::new(self);
        ctx.register_builtin_class()
            .expect("Failed to register builtin class");

        ctx.global()
            .set("Rong", ctx.host_namespace())
            .expect("Failed to add Rong object");
        ctx.host_namespace()
            .set("version", RONG_VERSION)
            .expect("Failed to add Rong.version");
        ctx.host_namespace()
            .set("revision", RONG_REVISION.unwrap_or("unknown"))
            .expect("Failed to add Rong.revision");

        ctx
    }

    /// # Warning
    /// testing purposes only and don't use it in production code.
    #[doc(hidden)]
    pub fn run_pending_jobs(&self) -> i32
    where
        R::Context: JSContextImpl<Runtime = R>,
        <R::Context as JSContextImpl>::Value: JSObjectOps,
    {
        let status = self.inner.run_pending_jobs();
        if !self.jobs_dropped(status) && NATIVE_CALL_DEPTH.with(Cell::get) == 0 {
            crate::rejection::deliver::<R::Context>(self);
        }
        status
    }

    /// Runs garbage collection on the JavaScript runtime.
    ///
    /// # Key Notes
    /// - This method triggers a garbage collection cycle to reclaim unused memory.
    /// - The exact behavior depends on the underlying JavaScript engine implementation.
    /// - Use this judiciously as it may impact performance.
    /// - QuickJS runs a full collection, including its cycle pass;
    ///   JavaScriptCore source builds a full collection and sweep; JSVM a full
    ///   collection under critical memory pressure. Apple's system
    ///   JavaScriptCore has no public synchronous collection: there this does
    ///   nothing, and the engine collects on its own schedule (see
    ///   [`JSRuntime::run_engine_timers`]).
    /// - The engine scans the native stack conservatively: an object a
    ///   just-returned frame held can survive one collection.
    pub fn run_gc(&self) {
        self.inner.run_gc();
    }

    /// Samples the runtime's current heap and allocator memory usage.
    ///
    /// Returns `Some(MemoryUsage)` on QuickJS, JavaScriptCore's `source`/JSCOnly
    /// backend, and HarmonyOS JSVM. Returns `None` when the backend has no
    /// public heap-statistics API (notably Apple's system
    /// `JavaScriptCore.framework`).
    ///
    /// This is a sampling call for tests, diagnostics, or a periodic gauge,
    /// not something to run per frame or per native call: QuickJS walks every
    /// object on the heap (O(heap)), and JSC / JSVM gather VM-wide heap
    /// statistics.
    pub fn memory_usage(&self) -> Option<MemoryUsage> {
        self.inner.memory_usage()
    }

    /// Runs the engine's own deferred work that is due on this thread, such as
    /// JavaScriptCore's timed collections and heap sweeping, and returns how
    /// long until it should run again (see [`JSRuntimeImpl::run_engine_timers`]).
    ///
    /// Rong's workers call this themselves. A thread that owns a runtime
    /// otherwise must call it to have that work done at all:
    /// - on the thread that created the runtime, never while JavaScript runs
    ///   on it, and outside any `JSContext` call;
    /// - again within the returned delay, or at a bounded interval when it is
    ///   `Duration::MAX`, and after running JavaScript, which can schedule work;
    /// - `None` means the engine has no such work and the call is not needed.
    pub fn run_engine_timers(&self) -> Option<Duration> {
        self.inner.run_engine_timers()
    }

    /// The `Send + Sync` handle other threads use to abort JavaScript
    /// execution on this runtime. See [`InterruptHandle`].
    pub fn interrupt_handle(&self) -> InterruptHandle {
        self.interrupt.clone()
    }

    /// Counts a context a runtime service keeps for itself, so its handle to
    /// the runtime does not hold off shutdown. The service releases it in
    /// `on_shutdown`, before it drops the context.
    pub(crate) fn retain_internal_context(&self) {
        self.internal_contexts.set(self.internal_contexts.get() + 1);
    }

    pub(crate) fn release_internal_context(&self) {
        self.internal_contexts
            .set(self.internal_contexts.get().saturating_sub(1));
    }

    /// The runtime's monotonic clock, from when the runtime was made. A host gives
    /// `performance.now()` this origin so script time and timer deadlines agree.
    pub fn now(&self) -> crate::time::MonotonicTime {
        self.origin.elapsed()
    }

    /// Where [`JSRuntime::now`] starts.
    pub fn time_origin(&self) -> crate::time::TimeOrigin {
        self.origin
    }

    /// Get or initialize a runtime service
    /// If the service is not registered, it will be initialized with default values
    pub fn get_or_init_service<T: JSRuntimeService + Default>(&self) -> &T {
        if let Some(service) = self.services.get::<T>() {
            service
        } else {
            let service = T::default();
            self.services.register(service);
            self.services
                .get::<T>()
                .expect("Service should be registered")
        }
    }
}

impl<R: JSRuntimeImpl> Drop for JSRuntime<R> {
    fn drop(&mut self) {
        if Rc::strong_count(&self.inner) == 1 + self.internal_contexts.get() {
            self.rejections.clear();
            // Drain services while the engine is still alive. ServiceContainer's
            // subsequent drop then observes an empty map and cannot run hooks twice.
            self.services.shutdown();
        }
    }
}

impl<C: JSContextImpl> JSContext<C> {
    /// used to create object instance as function
    pub(crate) fn register_builtin_class(&self) -> JSResult<()>
    where
        C::Value: JSObjectOps + JSTypeOf + JSValueConversion + JSArrayOps + 'static,
        C: JSErrorFactory + JSExceptionThrower,
    {
        self.register_hidden_class::<RustFunc<C::Value>>()?;
        self.register_hidden_class::<JSBytesData>()?;
        Ok(())
    }
}

pub trait JSEngine: Sized {
    type Value: JSValueImpl<Context = Self::Context>
        + JSObjectOps
        + JSTypeOf
        + JSValueConversion
        + JSArrayOps
        + 'static;
    type Context: JSContextImpl<Value = Self::Value, Runtime = Self::Runtime>
        + JSErrorFactory
        + JSExceptionThrower;
    type Runtime: JSRuntimeImpl<Context = Self::Context> + 'static;

    /// JS engine name
    fn name() -> &'static str;

    /// JS engine version
    fn version() -> String;

    /// Creates a new JavaScript runtime instance.
    ///
    /// # Key Notes
    /// - One thread have only one runtime instance.
    /// - This ensures proper isolation and thread-safety in JavaScript execution.
    fn runtime() -> JSRuntime<Self::Runtime> {
        Self::runtime_with_interrupt(InterruptHandle::new())
    }

    /// Creates a runtime bound to a pre-existing [`InterruptHandle`], so the
    /// handle can be shared with other threads before the runtime exists
    /// (e.g. a worker pool creates the runtime lazily on its own thread).
    fn runtime_with_interrupt(handle: InterruptHandle) -> JSRuntime<Self::Runtime> {
        let runtime = Rc::new(Self::Runtime::new());
        let preemption = runtime.install_interrupt(handle.signal());
        handle.bind_engine(preemption);
        JSRuntime {
            inner: runtime,
            rejections: Rc::default(),
            waiters: Rc::default(),
            services: ServiceContainer::new(),
            internal_contexts: Rc::default(),
            engine: Self::name(),
            interrupt: handle,
            origin: crate::time::TimeOrigin::now(),
        }
    }
}

/// A trait for runtime services that can be attached to JSRuntime
pub trait JSRuntimeService: 'static {
    /// Called when the service is being initialized
    fn on_init(&self) {}

    /// Called when the service is being shutdown
    fn on_shutdown(&self) {}
}

/// A container for runtime services with proper lifecycle management
#[derive(Clone)]
struct ServiceContainer {
    services: Rc<RefCell<HashMap<TypeId, Box<dyn JSRuntimeService>>>>,
}

impl ServiceContainer {
    fn new() -> Self {
        Self {
            services: Rc::new(RefCell::new(HashMap::new())),
        }
    }

    fn register<T: JSRuntimeService>(&self, extension: T) {
        let mut services = self.services.borrow_mut();
        extension.on_init();
        services.insert(TypeId::of::<T>(), Box::new(extension));
    }

    fn get<T: JSRuntimeService>(&self) -> Option<&T> {
        // SAFETY: This is safe because:
        // 1. We only insert services through register<T>
        // 2. TypeId is unique for each type
        // 3. The extension is never removed until container is dropped
        // 4. The RefCell ensures we don't have multiple mutable borrows
        unsafe {
            let services = self.services.borrow();
            services
                .get(&TypeId::of::<T>())
                .map(|ext| &*(ext.as_ref() as *const dyn JSRuntimeService as *const T))
        }
    }

    fn shutdown(&self) {
        let services = self
            .services
            .borrow_mut()
            .drain()
            .map(|(_, service)| service)
            .collect::<Vec<_>>();
        for ext in services {
            ext.on_shutdown();
        }
    }
}

impl Drop for ServiceContainer {
    fn drop(&mut self) {
        // Only shutdown if we're the last reference
        if Rc::strong_count(&self.services) == 1 {
            self.shutdown();
        }
    }
}
