//! How a host runs the callbacks rong schedules on its own, such as timers: inside the host's own
//! task discipline (a time budget, an abort, its microtask checkpoint), with one place where their
//! exceptions go.
use crate::{JSContext, JSContextImpl, JSObjectOps, RongJSError};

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
