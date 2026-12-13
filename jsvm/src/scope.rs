//! A handle scope around each backend operation, so the handles an operation
//! creates are freed when it returns. Values leaving an operation survive it:
//! each holds a persistent reference or keeps its primitive by value.
//!
//! The outermost operation on an env also enters its context. V8 enters
//! contexts and opens handle scopes as a stack per isolate, so neither may
//! outlive the operation: contexts of one VM are created and dropped in any
//! order, and a context left entered would have to be exited out of turn.

use crate::jsvm;
use std::cell::{Cell, RefCell};
use std::marker::PhantomData;
use std::ptr;

// Operations in progress per env. Per env, not per thread: an operation on one
// env that re-enters another (through a native callback) must still give the
// second env its own scope, which may belong to another VM.
thread_local! {
    // Already const; clippy reports it as not on the OHOS target.
    #[allow(clippy::missing_const_for_thread_local)]
    static DEPTH: RefCell<Vec<(usize, u32)>> = const { RefCell::new(Vec::new()) };

    // Engine work running outside any operation: a microtask checkpoint, a
    // collection, a finalizer, or the teardown of an env.
    static BUSY: Cell<u32> = const { Cell::new(0) };

    // Teardown waiting for the thread to leave the engine.
    #[allow(clippy::missing_const_for_thread_local)]
    static DEFERRED: RefCell<Deferred> = const { RefCell::new(Deferred(Vec::new())) };
}

struct Deferred(Vec<Box<dyn FnOnce()>>);

impl Drop for Deferred {
    // The thread ends with teardown still waiting: run it, so no env outlives its VM.
    fn drop(&mut self) {
        for teardown in std::mem::take(&mut self.0) {
            teardown();
        }
    }
}

/// The thread is ending: its deferred teardown runs while thread-locals are destroyed, and the
/// VM goes next, so nothing runs JS again.
pub(crate) fn exiting() -> bool {
    DEFERRED.try_with(|_| ()).is_err()
}

/// Marks engine work that runs JS or collects garbage outside an [`OpScope`].
/// Teardown asked for meanwhile waits until it ends.
pub(crate) struct Busy {
    settle: bool,
}

impl Busy {
    /// Engine work started from Rust; runs deferred teardown when it ends.
    pub(crate) fn enter() -> Self {
        let _ = BUSY.try_with(|busy| busy.set(busy.get() + 1));
        Self { settle: true }
    }

    /// A finalizer: it runs inside a collection the engine is still walking,
    /// so it only defers.
    pub(crate) fn finalizing() -> Self {
        let _ = BUSY.try_with(|busy| busy.set(busy.get() + 1));
        Self { settle: false }
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        let _ = BUSY.try_with(|busy| busy.set(busy.get() - 1));
        if self.settle {
            settle();
        }
    }
}

/// Whether this thread is outside the engine: no operation, no checkpoint,
/// no collection, no finalizer.
fn idle() -> bool {
    BUSY.try_with(|busy| busy.get() == 0).unwrap_or(false)
        && DEPTH
            .try_with(|depth| depth.borrow().is_empty())
            .unwrap_or(false)
}

/// Runs `teardown` now if the thread is outside the engine, else once it
/// leaves. Destroying an env from inside a finalizer frees what the running
/// collection still walks, and from inside a call leaves JS running on it.
pub(crate) fn when_idle(teardown: impl FnOnce() + 'static) {
    if !idle() {
        let _ = DEFERRED.try_with(|deferred| deferred.borrow_mut().0.push(Box::new(teardown)));
        return;
    }
    {
        let _busy = Busy::finalizing();
        teardown();
    }
    settle();
}

/// Runs deferred teardown once the thread is outside the engine.
fn settle() {
    while idle() {
        let batch = DEFERRED
            .try_with(|deferred| std::mem::take(&mut deferred.borrow_mut().0))
            .unwrap_or_default();
        if batch.is_empty() {
            return;
        }
        // Teardown runs finalizers; what they release waits for the next pass.
        let _busy = Busy::finalizing();
        for teardown in batch {
            teardown();
        }
    }
}

/// Opens a handle scope for the outermost operation on its env; nested
/// operations add to it. Inside a native callback driven from Rust, every
/// operation is nested, so its handles stay until the callback returns:
/// [`OpScope::enter_new`] bounds a long batch there. Lives on the stack of one synchronous backend
/// function: not `Send`, never held across an await.
pub(crate) struct OpScope {
    env: jsvm::JSVM_Env,
    env_scope: jsvm::JSVM_EnvScope,
    scope: jsvm::JSVM_HandleScope,
    _not_send: PhantomData<*const ()>,
}

impl OpScope {
    pub(crate) fn enter(env: jsvm::JSVM_Env) -> Self {
        Self::open(env, false)
    }

    /// Opens a scope even inside an operation in progress, so an embedder can
    /// bound the handles of each step of a long batch within one native call.
    pub(crate) fn enter_new(env: jsvm::JSVM_Env) -> Self {
        Self::open(env, true)
    }

    fn open(env: jsvm::JSVM_Env, always: bool) -> Self {
        let key = env as usize;
        let outermost = DEPTH.with(|depth| {
            let mut depth = depth.borrow_mut();
            match depth.iter_mut().find(|(e, _)| *e == key) {
                Some((_, n)) => {
                    *n += 1;
                    *n == 1
                }
                None => {
                    depth.push((key, 1));
                    true
                }
            }
        });
        let mut env_scope: jsvm::JSVM_EnvScope = ptr::null_mut();
        if outermost && !env.is_null() {
            let status = unsafe { jsvm::OH_JSVM_OpenEnvScope(env, &mut env_scope) };
            if status != jsvm::JSVM_Status_JSVM_OK {
                env_scope = ptr::null_mut();
            }
        }
        let mut scope: jsvm::JSVM_HandleScope = ptr::null_mut();
        if (outermost || always) && !env.is_null() {
            let status = unsafe { jsvm::OH_JSVM_OpenHandleScope(env, &mut scope) };
            if status != jsvm::JSVM_Status_JSVM_OK {
                scope = ptr::null_mut();
            }
        }
        Self {
            env,
            env_scope,
            scope,
            _not_send: PhantomData,
        }
    }
}

impl Drop for OpScope {
    fn drop(&mut self) {
        if !self.scope.is_null() {
            // A pending exception lives on the VM, not in the scope; callers
            // read it into a kept value before the scope closes.
            unsafe {
                jsvm::OH_JSVM_CloseHandleScope(self.env, self.scope);
            }
        }
        if !self.env_scope.is_null() {
            unsafe {
                jsvm::OH_JSVM_CloseEnvScope(self.env, self.env_scope);
            }
        }
        DEPTH.with(|depth| {
            let mut depth = depth.borrow_mut();
            let key = self.env as usize;
            if let Some(i) = depth.iter().position(|(e, _)| *e == key) {
                depth[i].1 -= 1;
                if depth[i].1 == 0 {
                    depth.swap_remove(i);
                }
            }
        });
        settle();
    }
}
