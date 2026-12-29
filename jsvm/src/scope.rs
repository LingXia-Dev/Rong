//! VM entries form a stack per thread, contexts and handles a stack per VM.
//! VMs and contexts end in any order, so contexts and handles are left with the
//! operation. Entering a VM is slow: the last one used stays entered beneath the
//! operations, until another is used or it ends.

use crate::context::{context_guard_from_env, vm_of_env};
use crate::jsvm;
use std::cell::{Cell, RefCell};
use std::mem::ManuallyDrop;
use std::ptr;

type Entry = (jsvm::JSVM_VM, jsvm::JSVM_Env);
type Teardown = Box<dyn FnOnce()>;

thread_local! {
    // Only the top can be shared. A callback can go A -> B -> A.
    static CURRENT: Cell<Entry> = const { Cell::new((ptr::null_mut(), ptr::null_mut())) };
    // The VM left entered between operations; one of ours, so it cannot end unseen.
    static PARKED: Parked = const { Parked(Cell::new((ptr::null_mut(), ptr::null_mut()))) };
    static BUSY: Cell<u32> = const { Cell::new(0) };

    // DestroyEnv can release another env even during thread exit. Keep the
    // queue accessible to those finalizers while OnExit drains it.
    #[allow(clippy::missing_const_for_thread_local)]
    static DEFERRED: RefCell<ManuallyDrop<Vec<Teardown>>> =
        const { RefCell::new(ManuallyDrop::new(Vec::new())) };
    static ON_EXIT: OnExit = const { OnExit };
}

struct OnExit;

impl Drop for OnExit {
    fn drop(&mut self) {
        settle();
    }
}

struct Parked(Cell<(jsvm::JSVM_VM, jsvm::JSVM_VMScope)>);

impl Parked {
    /// Only between operations: the parked VM lies beneath all of them.
    fn close(&self) {
        let (vm, scope) = self.0.replace((ptr::null_mut(), ptr::null_mut()));
        if !vm.is_null() {
            unsafe {
                jsvm::OH_JSVM_CloseVMScope(vm, scope);
            }
        }
    }
}

// A value another thread-local keeps can enter its VM after `OnExit` ran.
impl Drop for Parked {
    fn drop(&mut self) {
        self.close();
    }
}

/// No more JS runs while thread-local teardown drains the queue.
pub(crate) fn exiting() -> bool {
    ON_EXIT.try_with(|_| ()).is_err()
}

/// Defers teardown while a collection or teardown still walks the env.
pub(crate) struct Busy;

impl Busy {
    pub(crate) fn finalizing() -> Self {
        BUSY.set(BUSY.get() + 1);
        Self
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        BUSY.set(BUSY.get() - 1);
    }
}

fn idle() -> bool {
    BUSY.get() == 0 && CURRENT.get().0.is_null()
}

/// Destroying an env from inside a finalizer frees what the collection
/// still walks, and from inside a call leaves JS running on it.
pub(crate) fn when_idle(teardown: impl FnOnce() + 'static) {
    if !idle() {
        DEFERRED.with(|queue| queue.borrow_mut().push(Box::new(teardown)));
        return;
    }
    {
        let _busy = Busy::finalizing();
        teardown();
    }
    settle();
}

fn settle() {
    let _ = ON_EXIT.try_with(|_| ());
    while idle() {
        let batch = DEFERRED.with(|queue| std::mem::take(&mut **queue.borrow_mut()));
        if batch.is_empty() {
            return;
        }
        // Teardown runs finalizers. What they release waits for the next pass.
        let _busy = Busy::finalizing();
        for teardown in batch {
            teardown();
        }
    }
}

fn parked(vm: jsvm::JSVM_VM) -> bool {
    PARKED.try_with(|parked| parked.0.get().0) == Ok(vm)
}

fn unpark() {
    let _ = PARKED.try_with(Parked::close);
}

/// Leaves `vm` for good, before it is destroyed.
pub(crate) fn leave(vm: jsvm::JSVM_VM) {
    if parked(vm) {
        unpark();
    }
}

/// The engine called us: its VM is entered, though not always by us. Without this an
/// operation on another VM would close the parked one beneath the running script.
pub(crate) struct Called {
    previous: Entry,
}

impl Called {
    /// In a native function, which has the env entered and handles of its own.
    pub(crate) fn function(env: jsvm::JSVM_Env) -> Self {
        let previous = CURRENT.get();
        if previous.1 != env {
            CURRENT.set((vm_of_env(env, None), env));
        }
        Self { previous }
    }

    /// In a hook or a finalizer, which has neither.
    pub(crate) fn hook(env: jsvm::JSVM_Env) -> Self {
        let previous = CURRENT.get();
        if previous.0.is_null() {
            CURRENT.set((vm_of_env(env, None), ptr::null_mut()));
        }
        Self { previous }
    }
}

impl Drop for Called {
    fn drop(&mut self) {
        CURRENT.set(self.previous);
    }
}

fn open_vm(vm: jsvm::JSVM_VM) -> Option<jsvm::JSVM_VMScope> {
    let mut scope = ptr::null_mut();
    let status = unsafe { jsvm::OH_JSVM_OpenVMScope(vm, &mut scope) };
    (status == jsvm::JSVM_Status_JSVM_OK && !scope.is_null()).then_some(scope)
}

pub(crate) struct VmScope {
    vm: jsvm::JSVM_VM,
    // Null when the VM was entered already.
    scope: jsvm::JSVM_VMScope,
    previous: Entry,
}

impl VmScope {
    /// Enters a VM this crate made.
    pub(crate) fn enter(vm: jsvm::JSVM_VM) -> Option<Self> {
        Self::open(vm, || true)
    }

    /// `ours` tells whether this crate made the VM: another's may end unseen and never parks.
    pub(crate) fn open(vm: jsvm::JSVM_VM, ours: impl FnOnce() -> bool) -> Option<Self> {
        if vm.is_null() {
            return None;
        }
        let previous = CURRENT.get();
        let mut scope = ptr::null_mut();
        if previous.0.is_null() {
            if !parked(vm) {
                unpark();
                scope = open_vm(vm)?;
                if ours() && PARKED.try_with(|parked| parked.0.set((vm, scope))).is_ok() {
                    scope = ptr::null_mut();
                }
            }
        } else if previous.0 != vm {
            scope = open_vm(vm)?;
        }
        CURRENT.set((vm, ptr::null_mut()));
        Some(Self {
            vm,
            scope,
            previous,
        })
    }

    pub(crate) fn is_current(vm: jsvm::JSVM_VM) -> bool {
        !vm.is_null() && CURRENT.get().0 == vm
    }
}

impl Drop for VmScope {
    fn drop(&mut self) {
        if !self.scope.is_null() {
            unsafe {
                jsvm::OH_JSVM_CloseVMScope(self.vm, self.scope);
            }
        }
        CURRENT.set(self.previous);
        // Deferred teardown may destroy the VM we just left.
        if self.previous.0.is_null() {
            settle();
        }
    }
}

/// Nested operations on the current env share its handles unless the
/// embedder bounds a batch with [`OpScope::enter_new`].
pub(crate) struct OpScope {
    env: jsvm::JSVM_Env,
    env_scope: jsvm::JSVM_EnvScope,
    scope: jsvm::JSVM_HandleScope,
    // Drops after OpScope::drop closes the handle and env scopes.
    _vm: Option<VmScope>,
}

impl OpScope {
    pub(crate) fn enter(env: jsvm::JSVM_Env) -> Self {
        Self::open(env, false)
    }

    pub(crate) fn enter_new(env: jsvm::JSVM_Env) -> Self {
        Self::open(env, true)
    }

    fn open(env: jsvm::JSVM_Env, always: bool) -> Self {
        let mut op = Self {
            env,
            env_scope: ptr::null_mut(),
            scope: ptr::null_mut(),
            _vm: None,
        };
        if env.is_null() {
            return op;
        }
        if CURRENT.get().1 != env {
            let vm = vm_of_env(env, None);
            let Some(entry) = VmScope::open(vm, || context_guard_from_env(env).is_some()) else {
                return op;
            };
            op._vm = Some(entry);
            let status = unsafe { jsvm::OH_JSVM_OpenEnvScope(env, &mut op.env_scope) };
            if status == jsvm::JSVM_Status_JSVM_OK {
                CURRENT.set((vm, env));
            } else {
                op.env_scope = ptr::null_mut();
            }
        } else if !always {
            return op;
        }
        let status = unsafe { jsvm::OH_JSVM_OpenHandleScope(env, &mut op.scope) };
        if status != jsvm::JSVM_Status_JSVM_OK {
            op.scope = ptr::null_mut();
        }
        op
    }
}

impl Drop for OpScope {
    fn drop(&mut self) {
        if !self.scope.is_null() {
            // Pending exceptions survive the handle scope.
            unsafe {
                jsvm::OH_JSVM_CloseHandleScope(self.env, self.scope);
            }
        }
        if !self.env_scope.is_null() {
            unsafe {
                jsvm::OH_JSVM_CloseEnvScope(self.env, self.env_scope);
            }
        }
    }
}
