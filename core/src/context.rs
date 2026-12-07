use self::thrown_store::{ThrownValueHandle, ThrownValueStore};
use crate::rejection::{ContextTracker, RejectionEvent, RejectionEvents, Tracker};
use crate::{
    ClassSetup, FromJSValue, HostError, JSClass, JSObject, JSObjectOps, JSResult, JSRuntimeImpl,
    JSTypeOf, JSValue, JSValueImpl, Promise, RongJSError,
    source::{Source, SourceKind},
};
use crate::{JSRuntime, JSValueMapper};
use std::any::TypeId;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, RwLock};

pub(crate) mod thrown_store;
mod thrown_text;

/// Describes how a JavaScript engine registered promise handlers.
///
/// `core` owns the polling state machine and microtask draining. Engines only
/// report which registration path they performed so the shared layer can apply
/// the right follow-up behavior.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PromiseHandlerRegistration {
    /// The engine did not install any native handlers. `core` must fall back to
    /// `promise.then(onFulfilled, onRejected)`.
    #[default]
    JavaScriptOnly,
    /// The engine installed native handlers and no JavaScript fallback is needed.
    NativeOnly,
    /// The engine installed native handlers, but `core` should install a
    /// JavaScript `.then()` backup if the promise is still pending after the
    /// first microtask drain.
    NativeWithJavaScriptFallbackIfPending,
}

/// JSContextImpl represents a JavaScript context
///
/// # Safety
/// The implementation must ensure that:
/// 1. Value type implements Drop to properly clean up resources
/// 2. Context type implements Drop if it holds any resources that need cleanup
pub trait JSContextImpl {
    /// The JavaScript engine's native context type.
    ///
    /// This represents the raw, engine-specific context handle that is used internally
    type RawContext: Copy;

    /// The runtime type associated with this context.
    ///
    /// This specifies the JavaScript runtime implementation that this context belongs to.
    /// The runtime must implement JSRuntimeImpl and have its Context type set to Self.
    type Runtime: JSRuntimeImpl<Context = Self>;

    /// The JavaScript value type associated with this context.
    ///
    /// This specifies the type used to represent JavaScript values within this context.
    /// The value type must implement JSValueImpl and have its Context type set to Self.
    type Value: JSValueImpl<Context = Self>;

    /// Creates a new JavaScript context
    fn new(runtime: &Self::Runtime) -> Self;

    /// Converts the context to its FFI representation
    fn as_raw(&self) -> &Self::RawContext;

    /// Returns a unique identifier for the context that can be used as a key in CTX_OPAQUE
    ///
    /// This identifier must be:
    /// - Unique per context instance
    /// - Stable for the lifetime of the context
    /// - Suitable for use as a HashMap key
    ///
    /// # Returns
    /// A usize value that uniquely identifies this context instance
    fn context_id(ctx: &Self::RawContext) -> usize;

    /// the implementation need to make sure it has the ownship, like as new method
    /// generally, it should increase referen count of FFI Context
    fn from_borrowed_raw(ctx: Self::RawContext) -> Self;

    /// Evaluate JavaScript code
    fn eval(&self, source: Source) -> Self::Value;

    /// Get global object
    fn global(&self) -> Self::Value;

    /// Register class for rust type
    fn register_class<JC>(&self) -> Self::Value
    where
        JC: JSClass<Self::Value>;

    /// Calls a JavaScript function with the specified `this` value and arguments.
    ///
    /// # Arguments
    ///
    /// * `function` - The JavaScript function to call
    /// * `this` - Optional `this` value to use when calling the function
    /// * `argv` - Slice of arguments to pass to the function
    ///
    /// # Returns
    ///
    /// Returns the result of the function call as a JavaScript value
    fn call(&self, function: &Self::Value, this: Self::Value, argv: &[Self::Value]) -> Self::Value;

    /// Creates a new JavaScript Promise and returns a tuple containing:
    /// - The Promise object
    /// - The resolve function to fulfill the promise
    /// - The reject function to reject the promise
    fn promise(&self) -> (Self::Value, Self::Value, Self::Value);

    /// Registers resolve/reject handlers on a promise at the engine level.
    ///
    /// Engines can override this to use native APIs. The shared `core` future
    /// machinery will later drain microtasks and apply any declared JS fallback,
    /// so implementations should focus on registration and avoid embedding shared
    /// scheduling policy here.
    fn register_promise_handlers(
        &self,
        _promise: &Self::Value,
        _on_fulfilled: &Self::Value,
        _on_rejected: &Self::Value,
    ) -> PromiseHandlerRegistration {
        PromiseHandlerRegistration::JavaScriptOnly
    }

    /// Compiles JavaScript source code into bytecode format
    ///
    /// # Arguments
    /// * `source` - The JavaScript source code to compile
    ///
    /// # Returns
    /// * `Ok(Vec<u8>)` - The compiled bytecode as bytes if compilation succeeds
    /// * `Err(RongJSError)` - If compilation fails with one of these errors:
    ///   - `HostError::new(E_COMPILE, ...)`: General compilation error
    ///   - `HostError::new(E_NOT_SUPPORTED, ...).with_data(err_data!({ feature: "bytecode" }))`:
    ///     Bytecode compilation not supported by runtime
    fn compile_to_bytecode(&self, source: Source) -> Result<Vec<u8>, RongJSError>;

    /// Executes previously compiled bytecode
    ///
    /// # Arguments
    /// * `bytes` - The bytecode bytes to execute
    ///
    /// # Returns
    /// The result of executing the bytecode as a JavaScript value
    fn run_bytecode(&self, bytes: &[u8]) -> Self::Value;

    /// The promise rejection events this engine can report. An engine that
    /// reports any must implement [`JSContextImpl::install_rejection_hook`].
    fn rejection_events(&self) -> RejectionEvents {
        RejectionEvents::NONE
    }

    /// Makes the engine pass the rejections it sees in `ctx` to
    /// [`crate::rejection::record`]. Called when a context's first tracker is
    /// registered, and again on a later registration if it failed.
    fn install_rejection_hook(_ctx: &JSContext<Self>) -> JSResult<()>
    where
        Self: Sized,
    {
        Ok(())
    }
}

pub trait JSRawContext {
    type RawContext;
}

pub struct JSContext<C: JSContextImpl> {
    rc: Rc<JSContextInner<C>>,
    owns_lifecycle: bool,
}

struct JSContextInner<C: JSContextImpl> {
    inner: C,
    runtime: JSRuntime<C::Runtime>,
    rong: C::Value,
    services: ContextServiceContainer,
    lifecycle_owners: Cell<usize>,
}

/// A trait for context-scoped services that can be attached to JSContext.
///
/// This is similar to JSRuntimeService but scoped to a single JSContext instance.
/// Implementors can use on_shutdown to release resources that should be cleaned
/// up when the owning JSContext is dropped.
pub trait JSContextService: 'static {
    /// Called when the JSContext that owns this service is being shutdown.
    fn on_shutdown(&self) {}
}

/// A container for context services with proper lifecycle management.
struct ContextServiceContainer {
    services: RefCell<HashMap<TypeId, Box<dyn JSContextService>>>,
    retired_services: RefCell<Vec<Box<dyn JSContextService>>>,
    closed: Cell<bool>,
}

struct ContextState<T: 'static>(T);

/// Identifies a group of host tasks spawned on one context.
///
/// An embedder that serves several logical requests on one long-lived context
/// opens a scope per request. Work a request starts and forgets — a promise
/// that is neither awaited nor handed to a background-work API — belongs to
/// that scope, so cancelling it settles that work while the request that
/// started it is still the current one, instead of letting it resume during
/// the next request and observe *its* state.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TaskScope(u64);

/// Fewest handles a task list holds before it first sweeps finished ones.
const MIN_TASK_SWEEP: usize = 64;

/// Pushes `handle`, first sweeping finished handles once the list has grown to
/// `sweep_at`, then moving `sweep_at` to twice what is left. Sweeping on every
/// push instead rescans the whole list each time, which is quadratic in a
/// burst of spawns that have not run yet (10 000 `setTimeout` calls in one
/// script); this keeps each push O(1) amortized and the list within twice
/// its live handles.
fn push_task_handle<H>(
    handles: &mut Vec<H>,
    sweep_at: &Cell<usize>,
    handle: H,
    is_finished: fn(&H) -> bool,
) {
    if handles.len() >= sweep_at.get().max(MIN_TASK_SWEEP) {
        handles.retain(|handle| !is_finished(handle));
        sweep_at.set(handles.len() * 2);
    }
    handles.push(handle);
}

/// One scope's cancellation flag and the tasks it owns. Held by the registry
/// and by every task spawned while the scope was current.
#[derive(Default)]
pub(crate) struct TaskScopeState {
    cancelled: Cell<bool>,
    tasks: RefCell<Vec<tokio::task::AbortHandle>>,
    sweep_tasks_at: Cell<usize>,
}

impl TaskScopeState {
    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.get()
    }

    /// Takes ownership of a task spawned while this scope was current, so
    /// cancelling the scope can abort it.
    ///
    /// Finished handles are swept on the way in: a request that makes many
    /// host calls would otherwise accumulate one handle per call for as long
    /// as it runs.
    pub(crate) fn adopt(&self, task: tokio::task::AbortHandle) {
        push_task_handle(
            &mut self.tasks.borrow_mut(),
            &self.sweep_tasks_at,
            task,
            tokio::task::AbortHandle::is_finished,
        );
    }

    /// Aborts every unfinished task in the scope.
    ///
    /// The flag alone is not enough. It is only read the next time a task is
    /// polled, and a task parked on an upstream that never answers is never
    /// polled again — it would hold its connection or buffer until the context
    /// itself went away. Aborting makes the runtime drop the future instead.
    fn abort_tasks(&self) {
        for task in self.tasks.take() {
            task.abort();
        }
    }
}

#[derive(Clone, Default)]
struct ContextTaskRegistry {
    inner: Rc<ContextTaskRegistryInner>,
}

#[derive(Default)]
struct ContextTaskRegistryInner {
    closed: std::cell::Cell<bool>,
    tasks: RefCell<Vec<tokio::task::JoinHandle<()>>>,
    sweep_tasks_at: Cell<usize>,
    current_scope: RefCell<Option<(TaskScope, Rc<TaskScopeState>)>>,
    scopes: RefCell<HashMap<TaskScope, Rc<TaskScopeState>>>,
}

impl ContextTaskRegistry {
    fn spawn<F>(&self, future: F) -> Option<tokio::task::AbortHandle>
    where
        F: Future<Output = ()> + 'static,
    {
        if self.inner.closed.get() {
            return None;
        }

        let task = tokio::task::spawn_local(future);
        let abort_handle = task.abort_handle();
        push_task_handle(
            &mut self.inner.tasks.borrow_mut(),
            &self.inner.sweep_tasks_at,
            task,
            tokio::task::JoinHandle::is_finished,
        );
        Some(abort_handle)
    }

    fn begin_scope(&self) -> TaskScope {
        // Tokens may cross context (or runtime) boundaries. Never reuse an ID,
        // including after its originating context has been dropped.
        static NEXT_SCOPE: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_SCOPE
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .expect("task scope IDs exhausted");
        let scope = TaskScope(id);
        let state = Rc::new(TaskScopeState::default());
        self.inner.scopes.borrow_mut().insert(scope, state.clone());
        *self.inner.current_scope.borrow_mut() = Some((scope, state));
        scope
    }

    fn current_scope(&self) -> Option<(TaskScope, Rc<TaskScopeState>)> {
        self.inner.current_scope.borrow().clone()
    }

    fn enter_scope(&self, scope: Option<TaskScope>) -> Option<TaskScope> {
        let previous = self
            .inner
            .current_scope
            .borrow()
            .as_ref()
            .map(|(id, _)| *id);
        let next = scope.and_then(|scope| {
            self.inner
                .scopes
                .borrow()
                .get(&scope)
                .map(|state| (scope, state.clone()))
        });
        *self.inner.current_scope.borrow_mut() = next;
        previous
    }

    fn cancel_scope(&self, scope: TaskScope) -> bool {
        let Some(state) = self.inner.scopes.borrow_mut().remove(&scope) else {
            return false;
        };
        state.cancelled.set(true);
        state.abort_tasks();
        let clear = matches!(
            self.inner.current_scope.borrow().as_ref(),
            Some((current, _)) if *current == scope
        );
        if clear {
            *self.inner.current_scope.borrow_mut() = None;
        }
        true
    }

    fn abort_all(&self) -> Vec<tokio::task::JoinHandle<()>> {
        self.inner.closed.set(true);
        let tasks = self.inner.tasks.take();
        for task in &tasks {
            task.abort();
        }
        tasks
    }

    async fn shutdown(&self) {
        for task in self.abort_all() {
            let _ = task.await;
        }
    }
}

impl JSContextService for ContextTaskRegistry {
    fn on_shutdown(&self) {
        self.abort_all();
    }
}

impl<T: 'static> JSContextService for ContextState<T> {}

impl ContextServiceContainer {
    fn new() -> Self {
        Self {
            services: RefCell::new(HashMap::new()),
            retired_services: RefCell::new(Vec::new()),
            closed: Cell::new(false),
        }
    }

    fn register<T: JSContextService>(&self, service: T) {
        if self.closed.get() {
            service.on_shutdown();
            return;
        }
        let mut services = self.services.borrow_mut();
        let replaced = services.insert(TypeId::of::<T>(), Box::new(service));
        drop(services);
        if let Some(replaced) = replaced {
            // `get` returns references after releasing the RefCell borrow. Keep
            // replaced allocations alive so those references remain valid.
            self.retired_services.borrow_mut().push(replaced);
        }
    }

    fn get<T: JSContextService>(&self) -> Option<&T> {
        if self.closed.get() {
            return None;
        }
        // SAFETY: This is safe because:
        // 1. We only insert services through register<T>
        // 2. TypeId is unique for each type
        // 3. Replaced services remain allocated until the container is dropped
        // 4. The RefCell ensures we don't have multiple mutable borrows
        unsafe {
            let services = self.services.borrow();
            services
                .get(&TypeId::of::<T>())
                .map(|svc| &*(svc.as_ref() as *const dyn JSContextService as *const T))
        }
    }

    fn register_state<T: 'static>(&self, value: T) {
        if self.closed.get() {
            return;
        }
        let mut services = self.services.borrow_mut();
        let replaced = services.insert(
            TypeId::of::<ContextState<T>>(),
            Box::new(ContextState(value)),
        );
        drop(services);
        if let Some(replaced) = replaced {
            self.retired_services.borrow_mut().push(replaced);
        }
    }

    fn get_state<T: 'static>(&self) -> Option<&T> {
        if self.closed.get() {
            return None;
        }
        // SAFETY: We store `ContextState<T>` under its own TypeId in `register_state`.
        unsafe {
            let services = self.services.borrow();
            services
                .get(&TypeId::of::<ContextState<T>>())
                .map(|svc| {
                    &*(svc.as_ref() as *const dyn JSContextService as *const ContextState<T>)
                })
                .map(|state| &state.0)
        }
    }

    fn shutdown(&self) {
        if self.closed.replace(true) {
            return;
        }
        let services = self.services.borrow();
        for svc in services.values() {
            svc.on_shutdown();
        }
        let retired_services = self.retired_services.borrow();
        for svc in retired_services.iter() {
            svc.on_shutdown();
        }
    }
}

impl<C: JSContextImpl> AsRef<C> for JSContext<C> {
    fn as_ref(&self) -> &C {
        &self.rc.inner
    }
}

impl<C: JSContextImpl> JSContext<C> {
    /// Creates a new JavaScript context.
    ///
    /// This function:
    /// 1. Creates a JSContext instance with proper internal structure
    /// 2. Stores the context address in an opaque data structure for FFI callbacks
    /// 3. Sets up weak references to prevent memory leaks
    ///
    /// The context can be safely shared between callbacks and async tasks.
    ///
    /// # Safety
    /// - The context must be dropped on the same thread it was created on
    /// - The runtime must outlive the context
    ///
    /// # Example
    /// ```rust,no_run
    /// use rong_core::prelude::*;
    ///
    /// fn demo<E: JSEngine + 'static>() {
    ///     let runtime = E::runtime();
    ///     let _ctx = runtime.context();
    /// }
    /// ```
    pub(crate) fn new(runtime: &JSRuntime<C::Runtime>) -> Self
    where
        C::Value: JSObjectOps,
    {
        let raw_ctx = C::new(&runtime.inner);
        let rong = C::Value::new_object(&raw_ctx);

        let inner = JSContextInner {
            inner: raw_ctx,
            runtime: runtime.clone(),
            rong,
            services: ContextServiceContainer::new(),
            lifecycle_owners: Cell::new(1),
        };

        let ctx = JSContext {
            rc: Rc::new(inner),
            owns_lifecycle: true,
        };
        let weak = Rc::downgrade(&ctx.rc);

        // save stale address to opaque
        let serial = NEXT_CONTEXT_SERIAL.fetch_add(1, Ordering::Relaxed);
        let opaque = ContextOpaque::<C::Value>::new(weak, serial);
        let raw_ctx = ctx.rc.inner.as_raw();
        let key = C::context_id(raw_ctx);
        let entry = OpaqueEntry {
            opaque: Box::into_raw(opaque) as usize,
            serial,
            runtime: runtime_identity(runtime),
        };
        CTX_OPAQUE.write().unwrap().insert(key, entry);

        // Before any script can run in the context.
        let reader = thrown_text::ThrownReader::capture(&ctx);
        let data = ctx.get_opaque();
        unsafe { *(*data).thrown_reader.borrow_mut() = reader };

        ctx
    }

    pub(crate) fn raw(&self) -> &C::RawContext {
        self.rc.inner.as_raw()
    }

    /// Returns the host namespace object injected into the JavaScript global scope.
    pub fn host_namespace(&self) -> JSObject<C::Value> {
        let value = JSValue::from_raw(self, self.rc.as_ref().rong.clone());
        value.into()
    }

    /// As [`JSContext::from_borrowed_raw_ptr`], but `None` for a context that
    /// is closing or gone, for engine hooks that may fire during teardown.
    #[doc(hidden)]
    pub fn try_from_borrowed_raw_ptr(ptr: &C::RawContext) -> Option<Self> {
        let data = Self::_get_opaque(ptr);
        if data.is_null() {
            return None;
        }
        let rc = unsafe { &(*data).ctx_inner }.upgrade()?;
        Some(Self {
            rc,
            owns_lifecycle: false,
        })
    }

    /// Creates a JSContext from an FFI context pointer.
    ///
    /// This is used in callback scenarios where the JS engine provides a context pointer.
    /// From the JS engine's perspective, contexts created from the mainline and from
    /// callbacks are equivalent since they operate within the same execution context.
    /// The returned handle does not own the context lifecycle: keeping it across an
    /// async boundary cannot delay shutdown after all runtime-created owners are dropped.
    ///
    /// # Safety
    /// - The provided FFI context must be valid and properly aligned
    /// - The caller must ensure the context pointer remains valid for the duration of use
    /// - This should only be called with context pointers obtained from the JS engine
    /// - The returned reference must not outlive the original context
    ///
    /// # Example
    /// ```ignore
    /// // Pseudo-code: this is only usable with a real engine-provided raw context pointer.
    /// unsafe {
    ///     let ctx = JSContext::from_borrowed_raw_ptr(ffi_ctx);
    ///     // Use ctx for the duration of the callback
    /// }
    /// ```
    #[doc(hidden)]
    pub fn from_borrowed_raw_ptr(ptr: &C::RawContext) -> Self {
        let data = Self::_get_opaque(ptr);
        if data.is_null() {
            panic!("[JSContext] opaque is empty");
        } else {
            let ctx_inner = unsafe { &(*data).ctx_inner };
            if let Some(ctx) = ctx_inner.upgrade() {
                Self {
                    rc: ctx,
                    owns_lifecycle: false,
                }
            } else {
                panic!("[JSContext] context has been dropped");
            }
        }
    }

    /// Evaluate JavaScript code and return the result
    ///
    /// # Arguments
    /// * `source` - The JavaScript source code to evaluate
    ///
    /// # Returns
    /// * `Ok(T)` - The result of the evaluation if successful
    /// * `Err(RongJSError)` - If evaluation fails or throws an exception
    ///
    /// # Examples
    /// ```rust,no_run
    /// use rong_core::prelude::*;
    ///
    /// fn demo<E: JSEngine + 'static>() -> JSResult<()> {
    ///     let runtime = E::runtime();
    ///     let ctx = runtime.context();
    ///
    ///     let result: i32 = ctx.eval(Source::from_bytes("1 + 2"))?;
    ///     assert_eq!(result, 3);
    ///     Ok(())
    /// }
    /// ```
    pub fn eval<T>(&self, source: Source) -> JSResult<T>
    where
        C::Value: JSObjectOps,
        T: FromJSValue<C::Value>,
    {
        let aborts = self.begin_evaluation()?;
        let result = if let SourceKind::ByteCode(code) = source.kind() {
            self.rc.inner.run_bytecode(code)
        } else {
            self.rc.inner.eval(source)
        };
        // Native engines surface their own termination sentinel; report it as
        // E_INTERRUPTED without knowing which engine ran the code. Only an abort
        // the engine made counts: a request arriving as a script throws or
        // returns must not replace its own result. The sentinel is not a value
        // to convert (JavaScriptCore's is null), so this comes first.
        Self::check_engine_interrupt(&aborts)?;
        // Converting the result can run JavaScript too.
        let output = result.try_convert::<T>();
        Self::check_engine_interrupt(&aborts)?;
        output
    }

    /// Get the global object of the JavaScript context
    ///
    /// # Returns
    /// A JSObject representing the global object
    ///
    /// # Examples
    /// ```rust,no_run
    /// use rong_core::prelude::*;
    ///
    /// fn demo<E: JSEngine + 'static>() -> JSResult<()> {
    ///     let runtime = E::runtime();
    ///     let ctx = runtime.context();
    ///
    ///     let global = ctx.global();
    ///     global.set("myVar", 42)?;
    ///
    ///     let result: i32 = global.get("myVar")?;
    ///     assert_eq!(result, 42);
    ///     Ok(())
    /// }
    /// ```
    pub fn global(&self) -> JSObject<C::Value>
    where
        C::Value: JSTypeOf,
    {
        let raw = self.rc.inner.global();
        JSObject::from_js_value(self, JSValue::from_raw(self, raw)).unwrap()
    }

    fn register_class_with_visibility<JC>(&self, expose_on_global: bool) -> JSResult<()>
    where
        JC: JSClass<C::Value>,
        C::Value: JSObjectOps,
    {
        let registry = self
            .get_class_registry()
            .ok_or_else(|| HostError::new(crate::error::E_INTERNAL, "No Class registry!"))?;

        if registry.borrow().contains_key(&TypeId::of::<JC>()) {
            return Ok(());
        }

        let value = self.rc.inner.register_class::<JC>();

        let constructor = JSValue::from_raw(self, value.clone());
        JC::class_setup(&ClassSetup::new(constructor.clone().into(), self)?)?;
        if expose_on_global {
            let obj = self.global();
            obj.set(JC::NAME, constructor)?;
        }

        registry.borrow_mut().insert(TypeId::of::<JC>(), value);

        Ok(())
    }

    /// Register a JavaScript class for a Rust type.
    ///
    /// This function registers a JavaScript class constructor in the global object
    /// and stores it in the context's class registry. The class can then be used
    /// to create instances in JavaScript.
    ///
    /// ```ignore
    /// // Pseudo-code (requires a JS engine + a type that implements JSClass)
    /// context.register_class::<MyClass>();
    /// ```
    pub fn register_class<JC>(&self) -> JSResult<()>
    where
        JC: JSClass<C::Value>,
        C::Value: JSObjectOps,
    {
        self.register_class_with_visibility::<JC>(true)
    }

    /// Register a JavaScript class without exposing its constructor on the global object.
    ///
    /// This is for Rust-owned interop classes that must exist in the class registry
    /// but should not be directly constructed by JavaScript code.
    pub fn register_hidden_class<JC>(&self) -> JSResult<()>
    where
        JC: JSClass<C::Value>,
        C::Value: JSObjectOps,
    {
        self.register_class_with_visibility::<JC>(false)
    }

    /// Get class registry from context
    /// The constructors registered for `type_id` in the other open contexts
    /// of this context's runtime.
    pub(crate) fn classes_elsewhere_in_runtime(&self, type_id: TypeId) -> Vec<C::Value> {
        let own = self.get_opaque() as usize;
        let runtime = runtime_identity(self.runtime());
        let others: Vec<usize> = CTX_OPAQUE
            .read()
            .unwrap()
            .values()
            .filter(|entry| entry.runtime == runtime && entry.opaque != own)
            .map(|entry| entry.opaque)
            .collect();
        others
            .into_iter()
            .filter_map(|opaque| {
                let data = opaque as *mut ContextOpaque<C::Value>;
                // SAFETY: a runtime's contexts share its thread, and an entry
                // is removed before its context's data is freed.
                let registry = unsafe { (*data).registry.try_borrow().ok()? };
                registry.get(&type_id).cloned()
            })
            .collect()
    }

    pub(crate) fn get_class_registry(&self) -> Option<&RefCell<HashMap<TypeId, C::Value>>> {
        let data = self.get_opaque();
        if data.is_null() {
            None
        } else {
            unsafe { Some(&(*data).registry) }
        }
    }

    pub(crate) fn capture_thrown(&self, value: JSValue<C::Value>) -> ThrownValueHandle {
        let data = self.get_opaque();
        if data.is_null() {
            panic!("[JSContext] opaque is empty");
        }

        #[cfg(debug_assertions)]
        {
            let context_id = C::context_id(self.as_ref().as_raw());
            tracing::debug!(target: "rong", context_id, "capturing thrown JS value");
        }

        let serial = unsafe { (*data).serial };
        let mut store = unsafe { (*data).thrown.try_borrow_mut() }
            .expect("[JSContext] Fatal: ThrownValueStore already borrowed. Recursive error handling detected.");

        store.insert(serial, value.into_value())
    }

    /// The text of a thrown value, read without running script: `name: message`
    /// of an `Error`, or a string, number or boolean.
    pub(crate) fn describe_thrown(&self, value: &C::Value) -> Option<String>
    where
        C::Value: JSObjectOps,
    {
        let data = self.get_opaque();
        if data.is_null() {
            return None;
        }
        let reader = unsafe { (*data).thrown_reader.try_borrow().ok()? };
        reader.as_ref()?.describe(self, value)
    }

    /// The thrown value behind `handle`, which may have been captured in any
    /// context of this context's runtime.
    pub(crate) fn resolve_thrown(&self, handle: ThrownValueHandle) -> Option<JSValue<C::Value>> {
        let data = self.thrown_owner(handle);
        if data.is_null() {
            return None;
        }

        let serial = unsafe { (*data).serial };
        let store = unsafe { (*data).thrown.try_borrow().ok()? };
        store
            .get(serial, handle)
            .map(|v| JSValue::from_raw(self, v))
    }

    /// Removes and returns the thrown value behind `handle`, which may have
    /// been captured in any context of this context's runtime.
    pub(crate) fn take_thrown(&self, handle: ThrownValueHandle) -> Option<JSValue<C::Value>> {
        let data = self.thrown_owner(handle);
        if data.is_null() {
            return None;
        }

        let serial = unsafe { (*data).serial };
        let mut store = unsafe { (*data).thrown.try_borrow_mut().ok()? };
        store
            .take(serial, handle)
            .map(|v| JSValue::from_raw(self, v))
    }

    /// The promise rejection events this context's engine can report; see
    /// [`JSContext::set_rejection_tracker`].
    pub fn supports_rejection_tracking(&self) -> RejectionEvents {
        self.as_ref().rejection_events()
    }

    /// Calls `tracker` for the promise rejections of this context that nothing
    /// handled, and, if asked, for those handled later, once the job queue has
    /// drained. A rejection handled before the drain ends is not reported.
    /// Events arrive in the order they happened, `promise` and `reason` as
    /// they are; the reason may come from another context of the runtime.
    ///
    /// The tracker may run script. If it fails, the error is logged and the
    /// remaining events are still delivered. Rejections it causes are reported
    /// after the next drain. A promise rejected before a tracker was
    /// registered may be reported as handled later without having been
    /// reported as unhandled.
    ///
    /// Replaces the context's tracker. Asking for an event the engine cannot
    /// report (see [`JSContext::supports_rejection_tracking`]) is
    /// `E_NOT_SUPPORTED`; if the engine's hook cannot be installed, that error
    /// is returned and no tracker is set. The tracker is given the context it reports for; it
    /// should not hold an owning handle to this context, which would keep it
    /// open.
    pub fn set_rejection_tracker<F>(&self, events: RejectionEvents, tracker: F) -> JSResult<()>
    where
        F: Fn(&JSContext<C>, RejectionEvent<C::Value>) -> JSResult<()> + 'static,
    {
        let supported = self.supports_rejection_tracking();
        if !supported.covers(events) {
            return Err(HostError::new(
                crate::error::E_NOT_SUPPORTED,
                format!(
                    "this engine cannot report promise rejections {events:?}; it reports {supported:?}"
                ),
            )
            .with_data(crate::err_data!({ feature: "rejection_tracking" }))
            .into());
        }
        if events == RejectionEvents::NONE {
            self.clear_rejection_tracker();
            return Ok(());
        }
        let data = self.get_opaque();
        if data.is_null() {
            return Err(HostError::new(crate::error::E_INVALID_STATE, "context is closed").into());
        }
        let data = unsafe { &*data };
        if !data.rejection_hook.get() {
            C::install_rejection_hook(self)?;
            data.rejection_hook.set(true);
        }
        let tracker = ContextTracker {
            events,
            tracker: Rc::new(tracker),
        };
        let previous = data.rejection_tracker.borrow_mut().replace(tracker);
        if previous.is_none() {
            crate::rejection::tracker_added();
        }
        drop(previous);
        Ok(())
    }

    /// Stops reporting this context's promise rejections.
    pub fn clear_rejection_tracker(&self) {
        let data = self.get_opaque();
        if data.is_null() {
            return;
        }
        let previous = unsafe { (*data).rejection_tracker.borrow_mut().take() };
        if previous.is_some() {
            crate::rejection::tracker_removed();
        }
    }

    pub(crate) fn has_rejection_tracker(&self) -> bool {
        let data = self.get_opaque();
        !data.is_null() && unsafe { (*data).rejection_tracker.borrow().is_some() }
    }

    pub(crate) fn rejection_tracker(&self) -> Option<(RejectionEvents, Tracker<C>)> {
        let data = self.get_opaque();
        if data.is_null() {
            return None;
        }
        let tracker = unsafe { (*data).rejection_tracker.borrow() };
        tracker.as_ref().map(|t| (t.events, t.tracker.clone()))
    }

    /// Serial of this context, never reused; 0 once it is closed.
    pub(crate) fn serial(&self) -> u64 {
        let data = self.get_opaque();
        if data.is_null() {
            0
        } else {
            unsafe { (*data).serial }
        }
    }

    /// A non-owning handle to the open context with `serial` in `runtime`.
    pub(crate) fn of_runtime(runtime: &JSRuntime<C::Runtime>, serial: u64) -> Option<Self> {
        let runtime = runtime_identity(runtime);
        let data = CTX_OPAQUE
            .read()
            .unwrap()
            .values()
            .find(|entry| entry.serial == serial && entry.runtime == runtime)
            .map(|entry| entry.opaque as *mut ContextOpaque<C::Value>)?;
        let rc = unsafe { &(*data).ctx_inner }.upgrade()?;
        Some(Self {
            rc,
            owns_lifecycle: false,
        })
    }

    /// The data of the context that captured `handle`, if it is still open and
    /// shares this context's runtime; null otherwise. Values are usable in any
    /// context of the runtime that made them. Another runtime's context may
    /// live on another thread, so its data is never touched.
    fn thrown_owner(&self, handle: ThrownValueHandle) -> *mut ContextOpaque<C::Value> {
        let own = self.get_opaque();
        if !own.is_null() && unsafe { (*own).serial } == handle.serial {
            return own;
        }
        let runtime = runtime_identity(self.runtime());
        CTX_OPAQUE
            .read()
            .unwrap()
            .values()
            .find(|entry| entry.serial == handle.serial && entry.runtime == runtime)
            .map_or(std::ptr::null_mut(), |entry| {
                entry.opaque as *mut ContextOpaque<C::Value>
            })
    }

    /// Runs `f` and frees, when it returns, the engine handles made inside it;
    /// values kept in Rust survive. Inside one native call, the handles of
    /// every operation are otherwise freed only when that call returns, so a
    /// native function that does a large batch of work should run each
    /// iteration in its own scope. QuickJS just calls `f`.
    ///
    /// Source-built JavaScriptCore (Windows, Linux) holds the VM's API lock
    /// for the scope instead, so a batch of calls made from Rust is one VM
    /// entry: on Windows each entry otherwise walks the thread's whole stack.
    /// Promise jobs queued inside then run when the scope closes, as they do
    /// when an outermost call returns.
    ///
    /// ```rust,no_run
    /// use rong_core::prelude::*;
    ///
    /// fn demo<E: JSEngine + 'static>() -> JSResult<()> {
    ///     let runtime = E::runtime();
    ///     let ctx = runtime.context();
    ///     let items = JSArray::new(&ctx)?;
    ///     for i in 0..100_000 {
    ///         ctx.handle_scope(|| items.push(format!("item {i}")))?;
    ///     }
    ///     Ok(())
    /// }
    /// ```
    pub fn handle_scope<R>(&self, f: impl FnOnce() -> R) -> R {
        <C::Value as JSValueImpl>::in_new_handle_scope(self.rc.inner.as_raw(), f)
    }

    pub fn runtime(&self) -> &JSRuntime<C::Runtime> {
        &self.rc.runtime
    }

    /// Register a context-scoped service of a specific type.
    ///
    /// The service is stored by its concrete type. Only one instance of each
    /// service type can be registered for a given JSContext.
    pub fn set_service<T: JSContextService>(&self, service: T) {
        self.rc.services.register::<T>(service);
    }

    /// Get a previously registered context-scoped service by type.
    ///
    /// Returns None if no service of the requested type has been registered.
    pub fn get_service<T: JSContextService>(&self) -> Option<&T> {
        self.rc.services.get::<T>()
    }

    /// Store context-scoped state without implementing `JSContextService`.
    ///
    /// This is intended for simple values that don't need cleanup when the context is dropped.
    /// If you need cleanup, implement `JSContextService` and use `set_service` so `on_shutdown`
    /// can run during context teardown.
    pub fn set_state<T: 'static>(&self, value: T) {
        self.rc.services.register_state(value);
    }

    /// Get context-scoped state previously stored via `set_state`.
    pub fn get_state<T: 'static>(&self) -> Option<&T> {
        self.rc.services.get_state::<T>()
    }

    fn task_registry(&self) -> ContextTaskRegistry {
        if let Some(registry) = self.get_service::<ContextTaskRegistry>() {
            return registry.clone();
        }

        let registry = ContextTaskRegistry::default();
        self.set_service(registry.clone());
        registry
    }

    /// Spawn work that must not outlive this JavaScript context.
    pub fn spawn_task<F>(&self, future: F)
    where
        F: Future<Output = ()> + 'static,
    {
        let _ = self.task_registry().spawn(future);
    }

    /// Spawn context-owned work and return a handle for earlier cancellation.
    /// Returns `None` after context shutdown has started.
    pub fn spawn_task_with_handle<F>(&self, future: F) -> Option<tokio::task::AbortHandle>
    where
        F: Future<Output = ()> + 'static,
    {
        self.task_registry().spawn(future)
    }

    /// Cancel and drain all context-owned async work before releasing the context.
    pub async fn shutdown_tasks(&self) {
        self.task_registry().shutdown().await;
    }

    /// Run every service's [`JSContextService::on_shutdown`] now, without waiting for the last
    /// lifecycle owner to drop. A host tearing a context down calls this so resources such as an
    /// open database close at a known point, even when an engine keeps an owner alive until its
    /// garbage collector finalizes it. Later service lookups return `None`; the owner drop then
    /// skips the services. Idempotent.
    pub fn shutdown_services(&self) {
        self.rc.services.shutdown();
    }

    /// Open a task scope and make it current.
    ///
    /// Every host promise created from now on — `Promise::from_future`, which
    /// is what every async host method resolves through — belongs to this
    /// scope until another is entered. See [`TaskScope`].
    pub fn begin_task_scope(&self) -> TaskScope {
        self.task_registry().begin_scope()
    }

    /// The scope host promises are currently created in.
    pub fn current_task_scope(&self) -> Option<TaskScope> {
        self.task_registry().current_scope().map(|(scope, _)| scope)
    }

    /// Make `scope` current (or leave no scope at all) and return the previous
    /// one, for save-and-restore around a nested call.
    ///
    /// A cancelled or unknown scope cannot be entered, and passing one leaves
    /// **no** scope current rather than failing: host promises created after
    /// that belong to nothing and cannot be abandoned later. Restore a scope
    /// you saved, or open a fresh one; do not hold a [`TaskScope`] across the
    /// cancellation that ends it.
    pub fn enter_task_scope(&self, scope: Option<TaskScope>) -> Option<TaskScope> {
        self.task_registry().enter_scope(scope)
    }

    /// Abandon every unfinished host promise created in `scope`.
    ///
    /// Each one has its task aborted, so its future is dropped and whatever it
    /// held — a connection, a buffer, an in-flight request — is released now
    /// rather than whenever something next polls it. The promise is left
    /// unsettled, neither resolved nor rejected, so none of its continuations
    /// ever run: work a scope started and forgot cannot resume once the scope
    /// is over and observe state it was not written against.
    ///
    /// Promises that already resolved are unaffected, and their continuations
    /// are already queued: drain microtasks *before* cancelling if you want
    /// them to run.
    ///
    /// This is also how a scope is closed. A scope holds bookkeeping until it
    /// is cancelled, so cancel every scope you open, including the ones that
    /// left nothing pending — that case is cheap.
    ///
    /// Returns whether the scope existed.
    pub fn cancel_task_scope(&self, scope: TaskScope) -> bool {
        self.task_registry().cancel_scope(scope)
    }

    pub(crate) fn current_task_scope_state(&self) -> Option<Rc<TaskScopeState>> {
        self.task_registry().current_scope().map(|(_, state)| state)
    }

    /// Compile JavaScript source code to bytecode
    ///
    /// # Arguments
    /// * `code` - The JavaScript source code to compile. Accepts:
    ///   - &str: JavaScript source code as string
    ///   - &[u8]: JavaScript source code as bytes
    ///   - String: Owned JavaScript source code
    ///   - `Vec<u8>`: Owned JavaScript source code as bytes
    ///
    /// # Returns
    /// * `Ok(Source)` - Compiled bytecode wrapped in a Source, ready to be evaluated
    /// * `Err(RongJSError)` - If compilation fails
    ///
    /// # Example
    /// ```rust,no_run
    /// use rong_core::prelude::*;
    ///
    /// fn demo<E: JSEngine + 'static>() -> JSResult<()> {
    ///     let runtime = E::runtime();
    ///     let ctx = runtime.context();
    ///
    ///     // From string literal
    ///     let _bytecode = ctx.compile_to_bytecode("function add(a, b) { return a + b; }")?;
    ///
    ///     // From bytes
    ///     let _bytecode = ctx.compile_to_bytecode(b"let x = 1;")?;
    ///
    ///     Ok(())
    /// }
    /// ```
    pub fn compile_to_bytecode<T: AsRef<[u8]>>(&self, code: T) -> JSResult<Source> {
        let aborts = self.begin_evaluation()?;
        let result = self
            .rc
            .inner
            .compile_to_bytecode(Source::from_bytes(code.as_ref()))
            .map(Source::from_bytecode);
        Self::check_engine_interrupt(&aborts)?;
        result
    }

    /// Evaluate JavaScript code and handle both Promise and immediate results
    ///
    /// This function evaluates the provided JavaScript source code and:
    /// 1. If the result is a Promise, waits for it to resolve and returns the resolved value
    /// 2. If the result is not a Promise, returns it immediately
    ///
    /// # Arguments
    /// * `source` - The JavaScript source code to evaluate
    ///
    /// # Returns
    /// * `Ok(T)` - The result of the evaluation or resolved Promise value
    /// * `Err(RongJSError)` - If evaluation fails, throws an exception, or Promise rejects
    pub async fn eval_async<T>(&self, source: Source) -> JSResult<T>
    where
        C::Value: JSTypeOf + JSObjectOps + 'static,
        T: FromJSValue<C::Value> + 'static,
    {
        let aborts = self.begin_evaluation()?;
        let result = if let SourceKind::ByteCode(code) = source.kind() {
            self.rc.inner.run_bytecode(code)
        } else {
            self.rc.inner.eval(source)
        };

        Self::check_engine_interrupt(&aborts)?;

        if result.is_promise() {
            // From here the outcome is the promise's own, whatever JavaScript
            // the engine aborts meanwhile: that may be anyone's (a timer,
            // another evaluation). Nothing of this evaluation runs while it
            // waits, so what interrupts it is the request itself; without
            // that, a promise whose continuation was aborted would never end
            // the wait.
            let promise = Promise::from_js_value(self, JSValue::from_raw(self, result))?;
            let mut settled = promise.into_future::<T>();
            let mut requests = self.rc.runtime.interrupt.watch_requests();
            return std::future::poll_fn(|cx| {
                if let std::task::Poll::Ready(output) = std::pin::Pin::new(&mut settled).poll(cx) {
                    return std::task::Poll::Ready(output);
                }
                if requests.poll_requested(cx.waker()) {
                    return std::task::Poll::Ready(Err(Self::interrupted()));
                }
                std::task::Poll::Pending
            })
            .await;
        }

        let output = result.try_convert::<T>();
        Self::check_engine_interrupt(&aborts)?;
        output
    }

    /// Cooperative interruption layer: reject newly submitted evaluations
    /// while the runtime's interrupt flag is set, on every engine. Otherwise
    /// start recording the engine's aborts for this evaluation.
    fn begin_evaluation(&self) -> JSResult<crate::interrupt::EvaluationAborts<'_>> {
        if self.rc.runtime.interrupt.is_interrupted() {
            return Err(Self::interrupted());
        }
        Ok(self.rc.runtime.interrupt.begin_evaluation())
    }

    fn interrupted() -> RongJSError {
        crate::HostError::new(
            crate::error::E_INTERRUPTED,
            "JavaScript execution was interrupted",
        )
        .into()
    }

    /// E_INTERRUPTED when the engine aborted JavaScript during the evaluation.
    fn check_engine_interrupt(aborts: &crate::interrupt::EvaluationAborts<'_>) -> JSResult<()> {
        if aborts.aborted() {
            return Err(Self::interrupted());
        }
        Ok(())
    }

    fn get_opaque(&self) -> *mut ContextOpaque<C::Value> {
        let key = self.rc.inner.as_raw();
        Self::_get_opaque(key)
    }

    fn _get_opaque(raw_ctx: &C::RawContext) -> *mut ContextOpaque<C::Value> {
        let key = C::context_id(raw_ctx);
        if let Some(entry) = CTX_OPAQUE.read().unwrap().get(&key) {
            entry.opaque as *mut ContextOpaque<C::Value>
        } else {
            std::ptr::null_mut()
        }
    }
}

/// Container to hold the context-specific data for a JSContext.
///
/// # Fields
/// - `registry`: A pointer to a RefCell containing a HashMap that maps TypeId to type that implements JSValueImpl
/// - `ctx_inner`: Weak reference to the JSContextInner used to build JSContext from callback case
struct ContextOpaque<V: JSValueImpl> {
    registry: RefCell<HashMap<TypeId, V>>,
    /// Constructors for host errors by error name, and the `Reflect.construct`
    /// captured when the first one was registered.
    error_classes: RefCell<HashMap<String, V>>,
    reflect_construct: RefCell<Option<V>>,
    ctx_inner: Weak<JSContextInner<V::Context>>,
    thrown: RefCell<ThrownValueStore<V>>,
    serial: u64,
    rejection_tracker: RefCell<Option<ContextTracker<V::Context>>>,
    rejection_hook: Cell<bool>,
    /// `None` until the context is set up, and if its built-ins are missing.
    thrown_reader: RefCell<Option<thrown_text::ThrownReader<V>>>,
}

impl<V: JSValueImpl> ContextOpaque<V> {
    fn new(ctx_inner: Weak<JSContextInner<V::Context>>, serial: u64) -> Box<Self> {
        Box::new(Self {
            registry: RefCell::new(HashMap::new()),
            error_classes: RefCell::new(HashMap::new()),
            reflect_construct: RefCell::new(None),
            ctx_inner,
            thrown: RefCell::new(ThrownValueStore::new()),
            serial,
            rejection_tracker: RefCell::new(None),
            rejection_hook: Cell::new(false),
            thrown_reader: RefCell::new(None),
        })
    }
}

// Global HashMap to store ContextOpaque<V>
// Like JavaScriptCore engine, it does not provide API to save opaque on JS Context,
// that's why we introduce general solution CTX_OPAQUE
static CTX_OPAQUE: LazyLock<RwLock<HashMap<usize, OpaqueEntry>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

static NEXT_CONTEXT_SERIAL: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy)]
struct OpaqueEntry {
    /// `*mut ContextOpaque<V>`, owned by the context's thread.
    opaque: usize,
    serial: u64,
    /// See [`runtime_identity`].
    runtime: usize,
}

/// Unique among live runtimes: a context keeps its runtime alive, so no two
/// open contexts of different runtimes share it.
fn runtime_identity<R: JSRuntimeImpl>(runtime: &JSRuntime<R>) -> usize {
    Rc::as_ptr(&runtime.inner) as *const () as usize
}

impl<C> JSContext<C>
where
    C: JSContextImpl + crate::JSErrorFactory,
    C::Value: JSObjectOps + crate::JSArrayOps,
{
    /// Makes host errors named `name` instances of `constructor`.
    ///
    /// A [`HostError`] whose `name` matches is built as `new constructor(message)`,
    /// so `instanceof` holds and the engine records a stack; `code`, `reason`,
    /// `detail` and `data` are then set on it as for any host error. The class
    /// decides the error's `name`. Registering `"Error"` covers every host
    /// error built with [`HostError::new`]. Unregistered names keep the
    /// engine's built-in error types. If the constructor throws, the built-in
    /// error is used instead.
    ///
    /// The constructor is held by the context, not looked up on the global
    /// object, so script that replaces the global cannot change it.
    pub fn register_error_class(
        &self,
        name: &str,
        constructor: crate::JSFunc<C::Value>,
    ) -> JSResult<()> {
        if !constructor.as_js_value().is_constructor() {
            return Err(HostError::new(
                crate::error::E_INVALID_ARG,
                format!("error class for '{name}' is not a constructor"),
            )
            .with_name("TypeError")
            .into());
        }
        let data = self.get_opaque();
        if data.is_null() {
            return Err(HostError::new(crate::error::E_INTERNAL, "No context data").into());
        }
        let opaque = unsafe { &*data };
        if opaque.reflect_construct.borrow().is_none() {
            let reflect: JSObject<C::Value> = self.global().get("Reflect")?;
            let construct: crate::JSFunc<C::Value> = reflect.get("construct")?;
            *opaque.reflect_construct.borrow_mut() = Some(construct.as_value().clone());
        }
        opaque
            .error_classes
            .borrow_mut()
            .insert(name.to_string(), constructor.as_value().clone());
        Ok(())
    }

    /// Creates an error object (does not throw): from the class registered for
    /// `name` when there is one, otherwise the engine's built-in error.
    pub(crate) fn create_error(&self, name: &str, message: &str, code: Option<&str>) -> C::Value {
        if let Some(obj) = self.construct_registered_error(name, message) {
            if let Some(code) = code {
                let descriptor = crate::PropertyDescriptor::from_rust(self, code)
                    .writable()
                    .configurable()
                    .hidden();
                let _ = obj.define_property("code", descriptor);
            }
            return obj.into_value();
        }
        self.as_ref().new_error(name, message, code)
    }

    fn construct_registered_error(&self, name: &str, message: &str) -> Option<JSObject<C::Value>> {
        let data = self.get_opaque();
        if data.is_null() {
            return None;
        }
        let opaque = unsafe { &*data };
        let ctor = opaque.error_classes.borrow().get(name).cloned()?;
        let construct = opaque.reflect_construct.borrow().clone()?;

        let args = crate::JSArray::<C::Value>::new(self).ok()?;
        args.set(0, message).ok()?;
        let undefined = C::Value::create_undefined(self.as_ref());
        // Raw call: no promise-job checkpoint while an error is being built.
        let result = self
            .as_ref()
            .call(&construct, undefined, &[ctor, args.as_value().clone()]);
        let value = result.try_map(|v| JSValue::from_raw(self, v)).ok()?;
        value.into_object()
    }
}

impl<C: JSContextImpl> Drop for JSContext<C> {
    fn drop(&mut self) {
        if !self.owns_lifecycle {
            return;
        }

        let owners = self.rc.lifecycle_owners.get();
        debug_assert!(owners > 0, "JSContext lifecycle owner count underflow");
        let remaining = owners.saturating_sub(1);
        self.rc.lifecycle_owners.set(remaining);
        if remaining == 0 {
            // Borrowed handles may still exist in context-owned futures. Shutdown
            // must start when the last lifecycle owner is released so those
            // futures can be canceled instead of retaining the context forever.
            self.rc.services.shutdown();

            self.clear_rejection_tracker();
            self.rc.runtime.rejections.forget_context(self.serial());

            let raw_ctx = self.rc.inner.as_raw();
            let key = C::context_id(raw_ctx);
            let data = CTX_OPAQUE
                .write()
                .unwrap()
                .remove(&key)
                .map(|entry| entry.opaque as *mut ContextOpaque<C::Value>)
                .unwrap_or(std::ptr::null_mut());

            if !data.is_null() {
                unsafe {
                    // cleanup class registry
                    let registry = &(*data).registry;
                    registry.borrow_mut().clear();
                    (*data).error_classes.borrow_mut().clear();
                    (*data).reflect_construct.borrow_mut().take();

                    // cleanup ContextOpaque
                    let _ = Box::from_raw(data);
                }
            }
        }
    }
}

impl<C: JSContextImpl> Clone for JSContext<C> {
    fn clone(&self) -> Self {
        if self.owns_lifecycle {
            self.rc
                .lifecycle_owners
                .set(self.rc.lifecycle_owners.get() + 1);
        }
        Self {
            rc: Rc::clone(&self.rc),
            owns_lifecycle: self.owns_lifecycle,
        }
    }
}

impl<C: JSContextImpl> std::fmt::Debug for JSContext<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "JSContext {{ address: {:p}, ref_count: {}, lifecycle_owners: {}, owns_lifecycle: {} }}",
            self as *const _,
            Rc::strong_count(&self.rc),
            self.rc.lifecycle_owners.get(),
            self.owns_lifecycle
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{MIN_TASK_SWEEP, push_task_handle};
    use std::cell::Cell;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn a_burst_of_unfinished_tasks_is_checked_a_linear_number_of_times() {
        static CHECKS: AtomicUsize = AtomicUsize::new(0);
        fn running(_: &bool) -> bool {
            CHECKS.fetch_add(1, Ordering::Relaxed);
            false
        }

        const COUNT: usize = 10_000;
        let (mut handles, sweep_at) = (Vec::new(), Cell::new(0));
        for _ in 0..COUNT {
            push_task_handle(&mut handles, &sweep_at, false, running);
        }
        assert_eq!(handles.len(), COUNT);
        // Each sweep at least doubles the next one's threshold, so the sweeps
        // check fewer than 2 × COUNT handles in all; one per push would be
        // about COUNT² / 2.
        assert!(CHECKS.load(Ordering::Relaxed) < 2 * COUNT);
    }

    #[test]
    fn finished_tasks_are_swept_so_the_list_stays_small() {
        let (mut handles, sweep_at) = (Vec::new(), Cell::new(0));
        for _ in 0..10_000 {
            push_task_handle(&mut handles, &sweep_at, true, |finished| *finished);
        }
        assert!(handles.len() <= MIN_TASK_SWEEP);
    }
}
