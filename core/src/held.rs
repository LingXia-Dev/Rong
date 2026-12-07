//! JavaScript values that a JavaScript object keeps alive.
//!
//! A host object that holds a JS value from Rust roots that value: Rust is
//! invisible to the engine's collector. When the value leads back to the host
//! object (a listener closure over its target, a body stream over its response,
//! or just the object's own global), the pair is never collected, and on
//! JavaScriptCore a held value of any kind also keeps its whole context alive.
//!
//! [`Held`] stores the value on the JavaScript side instead, in a runtime-wide
//! `WeakMap` keyed by an owner object: the engine sees the value as reachable
//! exactly while the owner is, and collects cycles through it. Rust keeps only
//! a slot id: the store finds the owner through a `WeakRef` of its own, in a
//! context of its own, so a `Held` keeps no JS value, no user context and not
//! the runtime alive.

use crate::{
    FromJSValue, IntoJSValue, JSContext, JSFunc, JSObjectOps, JSResult, JSRuntimeService, JSTypeOf,
    JSValue, JSValueImpl, Source,
};
use std::cell::{Cell, RefCell};
use std::marker::PhantomData;
use std::rc::{Rc, Weak};

const HELPERS: &str = r#"(() => {
    const owners = new WeakMap();
    const refs = new Map();
    const slots = (owner) => {
        let found = owners.get(owner);
        if (found === undefined) {
            found = new Map();
            owners.set(owner, found);
        }
        return found;
    };
    const owner_of = (id) => refs.get(id)?.deref();
    return {
        hold(owner, id, value) {
            slots(owner).set(id, value);
            refs.set(id, new WeakRef(owner));
        },
        get(id) {
            const owner = owner_of(id);
            return owner === undefined ? undefined : owners.get(owner)?.get(id);
        },
        has(id) {
            const owner = owner_of(id);
            return owner !== undefined && owners.get(owner)?.has(id) === true;
        },
        set(id, value) {
            const owner = owner_of(id);
            if (owner !== undefined) slots(owner).set(id, value);
        },
        free(id) {
            const owner = owner_of(id);
            refs.delete(id);
            if (owner !== undefined) owners.get(owner)?.delete(id);
        },
    };
})()"#;

/// A JavaScript value kept alive by an owner object rather than by Rust.
///
/// The value lives exactly as long as the owner is reachable from JavaScript
/// (and the `Held` itself exists): store a `Held` in the owner's host data, or
/// in a closure the owner holds. [`Held::get`] returns `None` once the owner
/// has been collected. Clones share one slot.
///
/// A value made before its owner exists starts [unowned](Held::unowned): Rust
/// holds it, as a plain `JSValue` would, until [`Held::adopt`] hands it to the
/// owner. Owner and value may belong to different contexts of one runtime.
pub struct Held<T, V: JSValueImpl> {
    slot: Rc<Slot<V>>,
    _type: PhantomData<fn() -> T>,
}

impl<T, V: JSValueImpl> Clone for Held<T, V> {
    fn clone(&self) -> Self {
        Self {
            slot: self.slot.clone(),
            _type: PhantomData,
        }
    }
}

impl<T, V: JSValueImpl> std::fmt::Debug for Held<T, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Held").finish_non_exhaustive()
    }
}

enum State<V: JSValueImpl> {
    /// Rust holds the value until an owner adopts it.
    Unowned(V),
    /// The owner's slots hold the value, under `id`. The store goes with the
    /// runtime, whatever slots are left: they must not keep it.
    Owned {
        store: Weak<StoreInner<V>>,
        id: f64,
    },
    Dropped,
}

struct Slot<V: JSValueImpl> {
    state: RefCell<State<V>>,
}

impl<V: JSValueImpl> Drop for Slot<V> {
    fn drop(&mut self) {
        // This can run in a finalizer, where no JavaScript may run: free the
        // entry on the store's next call.
        if let State::Owned { store, id } = std::mem::replace(self.state.get_mut(), State::Dropped)
            && let Some(store) = store.upgrade()
        {
            store.pending_free.borrow_mut().push(id);
        }
    }
}

struct StoreInner<V: JSValueImpl> {
    ctx: JSContext<V::Context>,
    hold: JSFunc<V>,
    get: JSFunc<V>,
    has: JSFunc<V>,
    set: JSFunc<V>,
    free: JSFunc<V>,
    next_id: Cell<f64>,
    pending_free: RefCell<Vec<f64>>,
}

impl<V> StoreInner<V>
where
    V: JSValueImpl + JSObjectOps + JSTypeOf + 'static,
{
    fn flush(&self) {
        let pending = std::mem::take(&mut *self.pending_free.borrow_mut());
        for id in pending {
            let _ = self.free.call::<_, ()>(None, (id,));
        }
    }

    /// `value` as a value of the store's context.
    fn adopt(&self, value: &JSValue<V>) -> JSValue<V> {
        rebind(&self.ctx, value)
    }

    /// Puts `value` in `owner`'s slots; returns the slot id.
    fn hold(&self, owner: &crate::JSObject<V>, value: &JSValue<V>) -> JSResult<f64> {
        self.flush();
        let id = self.next_id.get();
        self.next_id.set(id + 1.0);
        self.hold.call::<_, ()>(
            None,
            (self.adopt(owner.as_js_value()), id, self.adopt(value)),
        )?;
        Ok(id)
    }
}

/// `value` as a value of `ctx`. Reading its raw handle makes one, so this runs
/// in a handle scope of its own: a `Held` is read from Rust with no JavaScript
/// call open (a future polled by the task runtime), where JSVM has none.
fn rebind<V: JSValueImpl>(ctx: &JSContext<V::Context>, value: &JSValue<V>) -> JSValue<V> {
    let raw = V::in_handle_scope(ctx.raw(), || {
        V::from_borrowed_raw(*ctx.raw(), value.as_value().raw_value_for_api())
    });
    JSValue::from_raw(ctx, raw)
}

/// The runtime's store: a context of its own, so the store keeps no user
/// context alive. The runtime does not count that context as a handle to
/// itself, so the store does not keep the runtime alive either.
struct HeldStore<V: JSValueImpl + 'static> {
    inner: RefCell<Option<Rc<StoreInner<V>>>>,
}

impl<V: JSValueImpl + 'static> Default for HeldStore<V> {
    fn default() -> Self {
        Self {
            inner: RefCell::new(None),
        }
    }
}

impl<V: JSValueImpl + 'static> JSRuntimeService for HeldStore<V> {
    fn on_shutdown(&self) {
        let inner = self.inner.borrow_mut().take();
        if let Some(inner) = inner {
            inner.ctx.runtime().release_internal_context();
        }
    }
}

fn store<V>(ctx: &JSContext<V::Context>) -> JSResult<Rc<StoreInner<V>>>
where
    V: JSValueImpl + JSObjectOps + JSTypeOf + 'static,
{
    let runtime = ctx.runtime();
    let service = runtime.get_or_init_service::<HeldStore<V>>();
    if let Some(inner) = service.inner.borrow().as_ref() {
        return Ok(inner.clone());
    }
    let store_ctx = JSContext::<V::Context>::new(runtime);
    let helpers: crate::JSObject<V> = store_ctx.eval(Source::from_bytes(HELPERS))?;
    let inner = Rc::new(StoreInner {
        hold: helpers.get("hold")?,
        get: helpers.get("get")?,
        has: helpers.get("has")?,
        set: helpers.get("set")?,
        free: helpers.get("free")?,
        ctx: store_ctx,
        next_id: Cell::new(0.0),
        pending_free: RefCell::new(Vec::new()),
    });
    runtime.retain_internal_context();
    *service.inner.borrow_mut() = Some(inner.clone());
    Ok(inner)
}

impl<T, V> Held<T, V>
where
    T: IntoJSValue<V> + FromJSValue<V>,
    V: JSValueImpl + JSObjectOps + JSTypeOf + 'static,
{
    /// Holds `value` for as long as `owner` is alive.
    pub fn new(owner: &crate::JSObject<V>, value: T) -> JSResult<Self> {
        let ctx = owner.context();
        let held = Self::unowned(&ctx, value);
        held.adopt(owner)?;
        Ok(held)
    }

    /// Holds `value` from Rust until [`Held::adopt`] gives it an owner.
    pub fn unowned(ctx: &JSContext<V::Context>, value: T) -> Self {
        Self {
            slot: Rc::new(Slot {
                state: RefCell::new(State::Unowned(value.into_js_value(ctx).into_value())),
            }),
            _type: PhantomData,
        }
    }

    /// Hands an unowned value to `owner`; does nothing if it has one already.
    pub fn adopt(&self, owner: &crate::JSObject<V>) -> JSResult<()> {
        let mut state = self.slot.state.borrow_mut();
        let State::Unowned(value) = &*state else {
            return Ok(());
        };
        let ctx = owner.context();
        let store = store::<V>(&ctx)?;
        let id = store.hold(owner, &JSValue::from_raw(&ctx, value.clone()))?;
        *state = State::Owned {
            store: Rc::downgrade(&store),
            id,
        };
        Ok(())
    }

    /// The value, in `ctx`; `None` once the owner has been collected.
    pub fn get(&self, ctx: &JSContext<V::Context>) -> JSResult<Option<T>> {
        let value = match &*self.slot.state.borrow() {
            State::Unowned(value) => JSValue::from_raw(ctx, value.clone()),
            State::Owned { store, id } => {
                let Some(store) = store.upgrade() else {
                    return Ok(None);
                };
                store.flush();
                let value: JSValue<V> = store.get.call(None, (*id,))?;
                if value.is_undefined() && !store.has.call::<_, bool>(None, (*id,))? {
                    return Ok(None);
                }
                value
            }
            State::Dropped => return Ok(None),
        };
        T::from_js_value(ctx, rebind(ctx, &value)).map(Some)
    }

    /// Replaces the value; does nothing once the owner has been collected.
    pub fn set(&self, ctx: &JSContext<V::Context>, value: T) -> JSResult<()> {
        let value = value.into_js_value(ctx);
        let mut state = self.slot.state.borrow_mut();
        match &mut *state {
            State::Unowned(held) => {
                *held = value.into_value();
                Ok(())
            }
            State::Owned { store, id } => {
                let Some(store) = store.upgrade() else {
                    return Ok(());
                };
                store.flush();
                let value = store.adopt(&value);
                store.set.call::<_, ()>(None, (*id, value))
            }
            State::Dropped => Ok(()),
        }
    }
}
