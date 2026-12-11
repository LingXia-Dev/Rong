//! Tasks on a context: the async work it owns, grouped into scopes a host can cancel, and how a
//! host runs the callbacks rong schedules on its own, such as timers, inside the host's own task
//! discipline (a time budget, an abort, its microtask checkpoint), with one place where their
//! exceptions go.
use crate::context::JSContextService;
use crate::{JSContext, JSContextImpl, JSObjectOps, RongJSError};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::future::Future;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

/// What a task rong runs is: its kind, and the owner the host gave it when it was created.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskOrigin {
    pub kind: TaskKind,
    pub owner: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TaskKind {
    /// A `setTimeout` or `setInterval` callback, or a host-class timer.
    Timer,
    /// A `queueMicrotask` callback (reported only; it runs inside the current task).
    Microtask,
}

/// A host's task discipline. The default runs the callback, then drains the runtime's microtasks.
pub trait TaskHost<C>: 'static
where
    C: JSContextImpl,
    C::Runtime: 'static,
    C::Value: JSObjectOps,
{
    /// Runs `task` as one task of the host and answers its result; rong passes an error on to
    /// [`TaskHost::report`] itself.
    fn run_task(
        &self,
        ctx: &JSContext<C>,
        origin: TaskOrigin,
        task: &mut dyn FnMut() -> Result<(), RongJSError>,
    ) -> Result<(), RongJSError> {
        let _ = origin;
        let result = task();
        ctx.runtime().run_pending_jobs();
        result
    }

    /// An exception a task or microtask threw, as the web's "report an exception".
    fn report(&self, ctx: &JSContext<C>, origin: TaskOrigin, error: RongJSError) {
        let _ = ctx;
        tracing::warn!(target: "rong", ?origin, "uncaught exception in a task: {error}");
    }
}

/// The default task discipline.
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultTaskHost;

impl<C> TaskHost<C> for DefaultTaskHost
where
    C: JSContextImpl,
    C::Runtime: 'static,
    C::Value: JSObjectOps,
{
}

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

impl<C: JSContextImpl> JSContext<C> {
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
