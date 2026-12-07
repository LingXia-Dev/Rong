use crate::{
    FromJSValue, IntoJSValue, JSContext, JSContextImpl, JSErrorFactory, JSFunc, JSObject,
    JSObjectOps, JSResult, JSTypeOf, JSValue, JSValueImpl, PromiseHandlerRegistration, RongJSError,
    function::JSParameterType,
};
use std::cell::RefCell;
use std::future::Future;
use std::marker::PhantomData;
use std::ops::Deref;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

/// Type alias for the return value of `promise()` function
type PromiseResult<V> = Result<(Promise<V>, JSFunc<V>, JSFunc<V>), RongJSError>;

/// Represents a JavaScript Promise object.
///
/// This struct wraps a JavaScript Promise and provides methods to interact with it.
pub struct Promise<V: JSValueImpl> {
    obj: JSObject<V>,
}

impl<V: JSValueImpl> Clone for Promise<V> {
    fn clone(&self) -> Self {
        Self {
            obj: self.obj.clone(),
        }
    }
}

impl<V: JSValueImpl> Deref for Promise<V> {
    type Target = JSObject<V>;
    fn deref(&self) -> &Self::Target {
        &self.obj
    }
}

impl<V> IntoJSValue<V> for Promise<V>
where
    V: JSValueImpl,
{
    fn into_js_value(self, _ctx: &JSContext<V::Context>) -> JSValue<V> {
        self.obj.into_js_value()
    }
}

impl<V> FromJSValue<V> for Promise<V>
where
    V: JSTypeOf,
{
    fn from_js_value(ctx: &JSContext<V::Context>, value: JSValue<V>) -> JSResult<Self> {
        let obj = JSObject::from_js_value(ctx, value)?;
        Ok(Self { obj })
    }
}

impl<C: JSContextImpl> JSContext<C> {
    /// Creates a new JavaScript Promise and returns the Promise along with its resolve and reject functions.
    ///
    /// # Returns
    /// A `Result` containing a tuple of:
    /// - The `Promise` object
    /// - The resolve function (`JSFunc<V>`)
    /// - The reject function (`JSFunc<V>`)
    ///
    /// # Errors
    /// Returns a `RongJSError` if the Promise creation fails.
    pub fn promise(&self) -> PromiseResult<C::Value>
    where
        C::Value: JSTypeOf,
    {
        let (promise, resolver, reject) = self.as_ref().promise();
        let promise = JSObject::from_js_value(self, JSValue::from_raw(self, promise))?;
        let resolver = JSFunc::from_js_value(self, JSValue::from_raw(self, resolver))?;
        let reject = JSFunc::from_js_value(self, JSValue::from_raw(self, reject))?;
        Ok((Promise { obj: promise }, resolver, reject))
    }
}

impl<V: JSValueImpl + 'static> Promise<V>
where
    V: JSObjectOps,
{
    /// Creates a new JavaScript Promise using the provided context.
    ///
    /// # Arguments
    /// * `ctx` - The JavaScript context in which to create the Promise.
    ///
    /// # Returns
    /// A `Result` containing a tuple of:
    /// - The `Promise` object
    /// - The resolve function (`JSFunc<V>`)
    /// - The reject function (`JSFunc<V>`)
    ///
    /// # Errors
    /// Returns a `RongJSError` if the Promise creation fails.
    pub fn new(ctx: &JSContext<V::Context>) -> PromiseResult<V> {
        ctx.promise()
    }

    /// Converts a Rust Future into a JavaScript Promise.
    ///
    /// # Returns
    /// A `Result` containing the Promise object
    ///
    /// # Errors
    /// Returns a `RongJSError` if the Promise creation fails.
    pub fn from_future<F, R>(
        ctx: &JSContext<V::Context>,
        root: Option<V>,
        future: F,
    ) -> JSResult<Promise<V>>
    where
        F: Future<Output = R> + 'static,
        R: IntoJSValue<V> + 'static,
        R: PromiseResolver<V>,
    {
        // Box the future before anything else holds it. Held inline, a large
        // host future is copied into the task below and again wherever it is
        // moved, and engines that check the native stack (JSVM's V8 limit is
        // fixed when the VM is created) reject the JS calls it makes.
        let mut future = Box::pin(future);
        let (promise, resolve, reject) = ctx.promise()?;
        // A host promise belongs to the task scope that was current when it was
        // created. Cancelling that scope abandons it: the future is dropped, so
        // whatever it holds is released, and the promise is left unsettled so
        // that none of its continuations ever run. That is the point — a
        // continuation of abandoned work would otherwise resume against
        // whatever state the context holds by then, which is not the state it
        // was written against.
        let scope = ctx.current_task_scope_state();
        let scope_for_registry = scope.clone();

        // Spawn a new async task to handle the future and keep `root` alive
        let task = ctx.spawn_task_with_handle(async move {
            let result = match scope {
                Some(scope) => {
                    let scoped = ScopedFuture {
                        scope: &scope,
                        future: future.as_mut(),
                    };
                    match scoped.await {
                        Some(result) => result,
                        None => {
                            // Returning drops the future — releasing whatever
                            // it held — along with `root` and both resolvers.
                            // Neither resolver is called, so the promise stays
                            // pending and no continuation of this call is ever
                            // queued.
                            return;
                        }
                    }
                }
                None => future.await,
            };
            // Keep the optional root alive until the future completes
            let _keep_root_alive = root;
            result.resolve_promise(resolve, reject);
        });
        // The scope owns the task from here, so cancelling it can abort the
        // future outright. The flag the task reads is only a fast path for
        // work that is still being polled.
        if let (Some(scope), Some(task)) = (scope_for_registry, task) {
            scope.adopt(task);
        }

        Ok(promise)
    }

    /// Creates a Promise already settled with `result`: fulfilled with the
    /// value, or rejected with the error as JS would catch it.
    ///
    /// Unlike [`Promise::from_future`] this spawns nothing, so it works in a
    /// context without a task executor and a task scope's cancellation never
    /// leaves it pending. Reactions still run as microtasks.
    pub fn settled<T>(ctx: &JSContext<V::Context>, result: JSResult<T>) -> JSResult<Promise<V>>
    where
        T: IntoJSValue<V>,
        V: crate::JSArrayOps,
        V::Context: JSErrorFactory,
    {
        let (promise, resolve, reject) = ctx.promise()?;
        let (settle, arg) = match result {
            Ok(value) => (
                resolve,
                <T as IntoJSValue<V>>::into_js_value(value, ctx).into_value(),
            ),
            Err(err) => (reject, err.into_catch_value(ctx).into_value()),
        };
        let this = V::create_undefined(ctx.as_ref());
        let _ = ctx.as_ref().call(settle.as_value(), this, &[arg]);
        Ok(promise)
    }

    /// Returns the `then` method of the Promise.
    ///
    /// This method is used to attach callbacks that will be called when the Promise is resolved.
    ///
    /// # Returns
    /// A `JSFunc<V>` representing the `then` method of the Promise.
    pub fn then(&self) -> JSResult<JSFunc<V>> {
        self.obj.get("then")
    }

    /// Returns the `catch` method of the Promise.
    ///
    /// This method is used to attach callbacks that will be called when the Promise is rejected.
    ///
    /// # Returns
    /// A `JSFunc<V>` representing the `catch` method of the Promise.
    pub fn catch(&self) -> JSResult<JSFunc<V>> {
        self.obj.get("catch")
    }

    pub fn into_object(self) -> JSObject<V> {
        self.obj
    }
}

/// Polls a host future while its task scope is live.
///
/// Resolves to `None` the first time the scope is found cancelled, so the
/// caller can drop the future and release whatever it held — a connection, a
/// buffer, an in-flight request — instead of carrying it to the end of the
/// context. Check both sides of the poll because a host future can reenter JS
/// or host code that cancels its own scope. Aborting a task does not interrupt
/// a poll that is already running.
struct ScopedFuture<'a, F> {
    scope: &'a std::rc::Rc<crate::context::TaskScopeState>,
    future: std::pin::Pin<&'a mut F>,
}

impl<F: Future> Future for ScopedFuture<'_, F> {
    type Output = Option<F::Output>;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let this = self.get_mut();
        if this.scope.is_cancelled() {
            return std::task::Poll::Ready(None);
        }
        let result = this.future.as_mut().poll(cx);
        if this.scope.is_cancelled() {
            Poll::Ready(None)
        } else {
            result.map(Some)
        }
    }
}

/// Converts a Rust future result into JavaScript Promise resolution
/// using the provided resolve/reject callbacks.
pub trait PromiseResolver<V: JSValueImpl> {
    fn resolve_promise(self, resolve: JSFunc<V>, reject: JSFunc<V>);
}

fn drain_microtasks<V>(ctx: &JSContext<V::Context>)
where
    V: JSObjectOps,
    <V::Context as crate::JSContextImpl>::Runtime: 'static,
{
    crate::runtime::microtask_checkpoint(ctx);
}

// Implement for RongJSError types
impl<V> PromiseResolver<V> for RongJSError
where
    V: JSObjectOps + crate::JSArrayOps,
    V::Context: JSErrorFactory,
    <V::Context as crate::JSContextImpl>::Runtime: 'static,
{
    fn resolve_promise(self, _resolve: JSFunc<V>, reject: JSFunc<V>) {
        let ctx = reject.context();
        let js_err = self.into_catch_value(&ctx);
        let _ = reject.call::<_, ()>(None, (js_err,));
        drain_microtasks::<V>(&ctx);
    }
}

// Implement for regular types
impl<V, T> PromiseResolver<V> for T
where
    T: IntoJSValue<V> + JSParameterType,
    V: JSObjectOps,
    <V::Context as crate::JSContextImpl>::Runtime: 'static,
{
    fn resolve_promise(self, resolve: JSFunc<V>, _reject: JSFunc<V>) {
        let ctx = resolve.context();
        let _ = resolve.call::<_, ()>(None, (self,));
        drain_microtasks::<V>(&ctx);
    }
}

// Specialized support for resolving Vec<T> without requiring JSParameterType on Vec
impl<V, T> PromiseResolver<V> for Vec<T>
where
    V: JSObjectOps + JSTypeOf + crate::JSArrayOps + 'static,
    T: IntoJSValue<V>,
    <V::Context as crate::JSContextImpl>::Runtime: 'static,
{
    fn resolve_promise(self, resolve: JSFunc<V>, _reject: JSFunc<V>) {
        let ctx = resolve.context();
        let arg = <Vec<T> as IntoJSValue<V>>::into_js_value(self, &ctx).into_value();
        let this = V::create_undefined(ctx.as_ref());
        let argv = [arg];
        let _ = ctx.as_ref().call(resolve.as_value(), this, &argv);
        drain_microtasks::<V>(&ctx);
    }
}

// Implement for JSResult types
impl<V, T> PromiseResolver<V> for JSResult<T>
where
    T: IntoJSValue<V>,
    V: JSObjectOps + crate::JSArrayOps,
    V::Context: JSErrorFactory,
    <V::Context as crate::JSContextImpl>::Runtime: 'static,
{
    fn resolve_promise(self, resolve: JSFunc<V>, reject: JSFunc<V>) {
        match self {
            Ok(value) => {
                let ctx = resolve.context();
                let arg = <T as IntoJSValue<V>>::into_js_value(value, &ctx).into_value();
                let this = V::create_undefined(ctx.as_ref());
                let argv = [arg];
                let _ = ctx.as_ref().call(resolve.as_value(), this, &argv);
                drain_microtasks::<V>(&ctx);
            }
            Err(err) => {
                let ctx = reject.context();
                let js_error_value = err.into_catch_value(&ctx).into_value();
                let this = V::create_undefined(ctx.as_ref());
                let argv = [js_error_value];
                let _ = ctx.as_ref().call(reject.as_value(), this, &argv);
                drain_microtasks::<V>(&ctx);
            }
        }
    }
}

pub struct PromiseFuture<V: JSValueImpl, T> {
    state: Option<Rc<RefCell<PromiseState<T>>>>,
    promise: Promise<V>,
    _marker: PhantomData<T>,
}

enum PromiseState<T> {
    Pending(Waker),
    Resolved(JSResult<T>),
}

impl<V: JSValueImpl, T> Unpin for PromiseFuture<V, T> {}

fn promise_state_is_pending<T>(state: &Rc<RefCell<PromiseState<T>>>) -> bool {
    matches!(&*state.borrow(), PromiseState::Pending(_))
}

fn attach_js_promise_handlers<V>(
    promise: &Promise<V>,
    resolve: &JSFunc<V>,
    reject: &JSFunc<V>,
) -> JSResult<()>
where
    V: JSValueImpl + JSObjectOps + 'static,
{
    promise
        .then()?
        .call::<_, ()>(Some(promise.obj.clone()), (resolve.clone(), reject.clone()))
}

fn register_future_handlers<V, T>(
    ctx: &JSContext<V::Context>,
    promise: &Promise<V>,
    resolve: &JSFunc<V>,
    reject: &JSFunc<V>,
    state: &Rc<RefCell<PromiseState<T>>>,
) -> JSResult<()>
where
    V: JSValueImpl + JSObjectOps + 'static,
    <V::Context as crate::JSContextImpl>::Runtime: 'static,
{
    crate::rejection::awaited(ctx, promise.obj.as_value());
    match ctx.as_ref().register_promise_handlers(
        promise.obj.as_value(),
        resolve.as_value(),
        reject.as_value(),
    ) {
        PromiseHandlerRegistration::JavaScriptOnly => {
            attach_js_promise_handlers(promise, resolve, reject)?;
            drain_microtasks::<V>(ctx);
        }
        PromiseHandlerRegistration::NativeOnly => {
            drain_microtasks::<V>(ctx);
        }
        PromiseHandlerRegistration::NativeWithJavaScriptFallbackIfPending => {
            drain_microtasks::<V>(ctx);
            if promise_state_is_pending(state) {
                attach_js_promise_handlers(promise, resolve, reject)?;
                drain_microtasks::<V>(ctx);
            }
        }
    }

    Ok(())
}

impl<V: JSValueImpl + 'static> Promise<V> {
    /// Converts the Promise into a Future that resolves to a value of type T.
    ///
    /// # Example
    /// ```rust,no_run
    /// use rong_core::prelude::*;
    ///
    /// fn demo<E: JSEngine + 'static>() -> JSResult<()> {
    ///     let runtime = E::runtime();
    ///     let ctx = runtime.context();
    ///
    ///     let promise: Promise<E::Value> = ctx.eval(Source::from_bytes("Promise.resolve(1)"))?;
    ///     let _future = promise.into_future::<i32>();
    ///     Ok(())
    /// }
    /// ```
    pub fn into_future<T>(self) -> PromiseFuture<V, T>
    where
        T: FromJSValue<V> + 'static,
    {
        PromiseFuture {
            state: None,
            promise: self,
            _marker: PhantomData::<T>,
        }
    }

    /// Like [`Promise::into_future`], with the callbacks attached at once
    /// rather than at the first poll: for a promise Rust got from a call that
    /// ran its jobs but left rejections undelivered, or whose future is
    /// awaited in a later task.
    pub(crate) fn into_attached_future<T>(self) -> JSResult<PromiseFuture<V, T>>
    where
        T: FromJSValue<V> + 'static,
        V: JSObjectOps,
    {
        let mut future = self.into_future();
        future.attach(Waker::noop())?;
        Ok(future)
    }
}

impl<V: JSValueImpl + 'static, T> PromiseFuture<V, T>
where
    T: FromJSValue<V> + 'static,
    V: JSObjectOps,
{
    /// Attaches the settle callbacks now and drains the microtask queue, so a
    /// rejection already queued is withdrawn before the drain can report it.
    fn attach(&mut self, waker: &Waker) -> JSResult<()> {
        // Create initial state with waker
        let state = Rc::new(RefCell::new(PromiseState::Pending(waker.clone())));
        self.state = Some(state.clone());

        let ctx = &self.promise.obj.context();

        // Clone state for callbacks
        let state = self.state.clone().unwrap();

        // resolved callback used to wake up future and save resolved value
        let resolve_state = state.clone();
        let resolve = JSFunc::new(ctx, move |ctx: JSContext<V::Context>, value: JSValue<V>| {
            //println!("resolve callback called");
            let mut state = resolve_state.borrow_mut();
            if !matches!(&*state, PromiseState::Pending(_)) {
                return;
            }

            let resolved = T::from_js_value(&ctx, value);

            if let PromiseState::Pending(waker) =
                std::mem::replace(&mut *state, PromiseState::Resolved(resolved))
            {
                waker.wake_by_ref();
            }
        })
        .unwrap();

        // rejected callback used to wake up future and save rejected value
        let reject_state = state.clone();
        let reject = JSFunc::new(
            ctx,
            move |_ctx: JSContext<V::Context>, reason: JSValue<V>| {
                //println!("reject callback called");
                let mut state = reject_state.borrow_mut();
                if !matches!(&*state, PromiseState::Pending(_)) {
                    return;
                }
                if let PromiseState::Pending(waker) = std::mem::replace(
                    &mut *state,
                    PromiseState::Resolved(Err(RongJSError::from_thrown_value(reason))),
                ) {
                    waker.wake_by_ref();
                }
            },
        )
        .unwrap();

        register_future_handlers(ctx, &self.promise, &resolve, &reject, &state)
    }
}

impl<V: JSValueImpl + 'static, T> Future for PromiseFuture<V, T>
where
    T: FromJSValue<V> + 'static,
    V: JSObjectOps,
{
    type Output = JSResult<T>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();

        // First poll: attach the callbacks, unless they were attached when
        // the future was made.
        if this.state.is_none()
            && let Err(err) = this.attach(cx.waker())
        {
            return Poll::Ready(Err(err));
        }

        if let Some(state) = &this.state {
            let mut state = state.borrow_mut();

            // Then check Promise state
            match &*state {
                PromiseState::Resolved(Ok(_)) => {
                    if let PromiseState::Resolved(Ok(success)) =
                        std::mem::replace(&mut *state, PromiseState::Pending(cx.waker().clone()))
                    {
                        return Poll::Ready(Ok(success));
                    }
                }
                PromiseState::Resolved(Err(_)) => {
                    if let PromiseState::Resolved(Err(err)) =
                        std::mem::replace(&mut *state, PromiseState::Pending(cx.waker().clone()))
                    {
                        return Poll::Ready(Err(err));
                    }
                }
                PromiseState::Pending(_) => {
                    // Update the waker
                    *state = PromiseState::Pending(cx.waker().clone());
                }
            }
        }

        Poll::Pending
    }
}
