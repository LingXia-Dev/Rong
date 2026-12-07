use rong::{function::*, *};
use std::collections::VecDeque;
use std::hash::Hash;
use std::rc::Rc;
use std::sync::Mutex;

/// Represents a key that can be used to identify an event type.
///
/// This enum supports both string and symbol event types, allowing for
/// flexible event identification similar to Node.js's EventEmitter.
///
/// # Variants
/// - `String(String)`: A string-based event type identifier
/// - `Symbol(JSSymbol)`: A symbol-based event type identifier
#[derive(Clone)]
pub enum EventKey {
    String(String),
    Symbol(JSSymbol),
}

impl From<String> for EventKey {
    fn from(s: String) -> Self {
        EventKey::String(s)
    }
}

impl From<&str> for EventKey {
    fn from(s: &str) -> Self {
        EventKey::String(s.to_string())
    }
}

impl From<JSSymbol> for EventKey {
    fn from(s: JSSymbol) -> Self {
        EventKey::Symbol(s)
    }
}

impl PartialEq for EventKey {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::String(l), Self::String(r)) => l == r,
            (Self::Symbol(l), Self::Symbol(r)) => l == r,
            _ => false,
        }
    }
}

impl Eq for EventKey {}

impl Hash for EventKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        core::mem::discriminant(self).hash(state);
    }
}

impl FromJSValue<JSEngineValue> for EventKey {
    fn from_js_value(ctx: &JSContext, value: JSValue) -> JSResult<Self> {
        if let Ok(key) = String::from_js_value(ctx, value.clone()) {
            return Ok(EventKey::String(key));
        }
        if let Ok(symbol) = JSSymbol::from_js_value(ctx, value.clone()) {
            return Ok(EventKey::Symbol(symbol));
        }
        // Other names (`emitter.on(1, …)`) are keyed by their string form.
        if let Ok(key) = value.to_string_coerced() {
            return Ok(EventKey::String(key));
        }
        Err(HostError::new(
            rong::error::E_INVALID_ARG,
            "EventKey must be Symbol or String!",
        )
        .with_name("TypeError")
        .into())
    }
}

impl IntoJSValue<JSEngineValue> for EventKey {
    fn into_js_value(self, ctx: &JSContext) -> JSValue {
        match self {
            EventKey::String(k) => JSValue::from_rust(ctx, k),
            EventKey::Symbol(k) => k.into_js_value(ctx),
        }
    }
}

// blanket implementing to make EventKey can be as extracted from JSFunc
impl rong::function::JSParameterType for EventKey {}

/// A listener, kept alive by the emitter's JS object rather than from Rust.
#[derive(Clone)]
struct EventListener {
    listener: Held<JSFunc>,
    // A boolean indicating the listener should be invoked at most once
    once: bool,
}

impl EventListener {
    fn get(&self, ctx: &JSContext) -> Option<JSFunc> {
        self.listener.get(ctx).ok().flatten()
    }

    fn is(&self, ctx: &JSContext, listener: &JSFunc) -> bool {
        self.get(ctx).is_some_and(|held| &held == listener)
    }
}

/// An event name as stored: a symbol is held by the emitter's JS object.
#[derive(Clone)]
enum StoredKey {
    String(String),
    Symbol(Held<JSSymbol>),
}

impl StoredKey {
    fn new(owner: &JSObject, key: EventKey) -> JSResult<Self> {
        Ok(match key {
            EventKey::String(name) => StoredKey::String(name),
            EventKey::Symbol(symbol) => StoredKey::Symbol(Held::new(owner, symbol)?),
        })
    }

    fn matches(&self, ctx: &JSContext, key: &EventKey) -> bool {
        match (self, key) {
            (StoredKey::String(stored), EventKey::String(key)) => stored == key,
            (StoredKey::Symbol(stored), EventKey::Symbol(key)) => stored
                .get(ctx)
                .ok()
                .flatten()
                .is_some_and(|stored| &stored == key),
            _ => false,
        }
    }

    fn key(&self, ctx: &JSContext) -> Option<EventKey> {
        match self {
            StoredKey::String(name) => Some(EventKey::String(name.clone())),
            StoredKey::Symbol(symbol) => symbol.get(ctx).ok().flatten().map(EventKey::Symbol),
        }
    }
}

/// Trait for objects that can emit events
///
/// When implementing this trait, users can use `EmitterExt` to add
/// Node.js style event emitter prototype methods to their class.
///
/// # Example
/// ```ignore
/// use rong::js_class;
/// use event::EventEmitter;
///
/// #[js_class]
/// struct MyEmitter {
///     events: EventEmitter,
/// }
///
/// impl Emitter for MyEmitter {
///     fn get_event_emitter(&self) -> EventEmitter {
///         &self.events
///     }
/// }
///
/// // Then use EmitterExt to add prototype methods
/// MyEmitter::add_node_event_target_prototype(ctx)?;
/// ```
pub trait Emitter
where
    Self: JSClass<JSEngineValue>,
{
    /// Get the internal events container
    fn get_event_emitter(&self) -> EventEmitter;

    /// Callback triggered when an event listener is added or removed
    ///
    /// This can be overridden to implement custom behavior when
    /// listeners change. The default implementation does nothing.
    fn on_event_changed(&self, _key: EventKey, _added: bool) -> JSResult<()> {
        Ok(())
    }
}

/// A trait for converting Rust errors into JavaScript event emissions.
///
/// This trait provides a convenient way to handle Rust errors by converting them into
/// JavaScript 'error' events, following the Node.js error handling pattern.
///
/// When an error occurs, it will:
/// 1. Try to emit an 'error' event with the error message
/// 2. If there are error listeners, the error will be handled by them
/// 3. If there are no error listeners, the error will be thrown as a JavaScript error
///
// # Returns
/// - `Ok(true)` if the error was emitted and handled by listeners
/// - `Ok(false)` if there was no error to emit
/// - `Err(...)` if there was an error but no listeners to handle it
pub trait EmitError {
    fn emit_error<M>(
        self,
        this: This<JSObject>,
        ctx: &JSContext,
        id: &'static str,
    ) -> JSResult<bool>
    where
        M: EmitterExt;
}

impl<T, E> EmitError for std::result::Result<T, E>
where
    E: ToString,
{
    fn emit_error<M>(
        self,
        this: This<JSObject>,
        ctx: &JSContext,
        id: &'static str,
    ) -> JSResult<bool>
    where
        M: EmitterExt,
    {
        let _ = id;
        match self {
            Err(err) => {
                let key = EventKey::String(String::from("error"));
                let err = err.to_string();
                let value = JSValue::from_rust(ctx, err.as_str());

                match M::do_emit(this, key.clone(), Rest(vec![value])) {
                    Ok(has) if has => Ok(true),
                    _ => Err(HostError::new(rong::error::E_ERROR, err).into()),
                }
            }
            Ok(_) => Ok(false),
        }
    }
}

// Automatically implement EmitterExt for all types that implement Emitter
impl<T> EmitterExt for T where T: Emitter + IntoJSValue<JSEngineValue> {}

pub trait EmitterExt
where
    Self: Emitter + IntoJSValue<JSEngineValue>,
{
    /// Inherits the prototype of the nodejs EventEmitter class constructor, adding node
    /// event emitter related prototype methods to the JavaScript environment
    fn add_node_event_target_prototype(ctx: &JSContext) -> JSResult<()> {
        let proto = Class::prototype::<Self>(ctx)?;

        // method: on and addListener
        let on = JSFunc::new(
            ctx,
            |this: This<JSObject>, key: EventKey, listener: JSFunc| {
                Self::add_event_listener(this, key, listener, false, false)
            },
        )?
        .name("on")?;
        proto.set("on", on.clone())?;
        proto.set("addListener", on)?;

        // method: once
        let once = JSFunc::new(
            ctx,
            |this: This<JSObject>, key: EventKey, listener: JSFunc| {
                Self::add_event_listener(this, key, listener, false, true)
            },
        )?
        .name("once")?;
        proto.set("once", once)?;

        // method: off and removeListener
        let off = JSFunc::new(ctx, Self::remove_event_listener)?.name("off")?;
        proto.set("off", off.clone())?;
        proto.set("removeListener", off)?;

        // methods: prependListener, prependOnceListener
        let prepend = JSFunc::new(
            ctx,
            |this: This<JSObject>, key: EventKey, listener: JSFunc| {
                Self::add_event_listener(this, key, listener, true, false)
            },
        )?
        .name("prependListener")?;
        let prepend_once = JSFunc::new(
            ctx,
            |this: This<JSObject>, key: EventKey, listener: JSFunc| {
                Self::add_event_listener(this, key, listener, true, true)
            },
        )?
        .name("prependOnceListener")?;
        proto.set("prependListener", prepend)?;
        proto.set("prependOnceListener", prepend_once)?;

        // method: eventNames
        let event_names = JSFunc::new(ctx, Self::event_names)?.name("eventNames")?;
        proto.set("eventNames", event_names)?;

        // method: emit
        let emit = JSFunc::new(ctx, Self::do_emit)?.name("emit")?;
        proto.set("emit", emit)?;

        // method: getMaxListeners
        let max_listener = JSFunc::new(ctx, Self::get_max_listeners)?.name("getMaxListeners")?;
        proto.set("getMaxListeners", max_listener)?;

        // method: setMaxListeners
        let max_listener = JSFunc::new(ctx, Self::set_max_listeners)?.name("setMaxListeners")?;
        proto.set("setMaxListeners", max_listener)?;

        // method: removeAllListeners
        let remove_all =
            JSFunc::new(ctx, Self::remove_all_listeners)?.name("removeAllListeners")?;
        proto.set("removeAllListeners", remove_all)?;

        // method: listenerCount
        let listener_count = JSFunc::new(ctx, Self::listener_count)?.name("listenerCount")?;
        proto.set("listenerCount", listener_count)?;

        Ok(())
    }

    /// Inherits the prototype of the Web EventTarget class constructor, adding Web
    /// event target related prototype methods to the JavaScript environment
    fn add_web_event_target_prototype(ctx: &JSContext) -> JSResult<()> {
        let proto = Class::prototype::<Self>(ctx)?;

        let on = JSFunc::new(
            ctx,
            |this: This<JSObject>, key: EventKey, listener: JSFunc| {
                Self::add_event_listener(this, key, listener, false, false)
            },
        )?
        .name("addEventListener")?;
        proto.set("addEventListener", on)?;

        let off = JSFunc::new(ctx, Self::remove_event_listener)?.name("removeEventListener")?;
        proto.set("removeEventListener", off)?;

        let dispatch = JSFunc::new(ctx, Self::dispatch_event)?.name("dispatchEvent")?;
        proto.set("dispatchEvent", dispatch)?;

        Ok(())
    }

    fn add_event_listener(
        this: This<JSObject>,
        key: EventKey,
        listener: JSFunc,
        prepend: bool,
        once: bool,
    ) -> JSResult<()> {
        let target = this.borrow::<Self>()?;
        let events = target.get_event_emitter();
        let is_new = events.add_listener(&this, key.clone(), listener, prepend, once)?;
        if is_new {
            target.on_event_changed(key, true)?;
        }
        Ok(())
    }

    fn remove_event_listener(
        this: This<JSObject>,
        key: EventKey,
        listener: JSFunc,
    ) -> JSResult<()> {
        let target = this.borrow::<Self>()?;
        let events = target.get_event_emitter();
        events.remove_listener(&this.context(), key, listener);
        Ok(())
    }

    fn event_names(this: This<JSObject>) -> JSResult<Vec<EventKey>> {
        let target = this.borrow::<Self>()?;
        let events = target.get_event_emitter();
        events.event_names(&this.context())
    }

    /// Emits an event with the given key and arguments.
    ///
    /// Returns `JSResult<bool>` where:
    /// - `true` if the event was successfully emitted
    /// - `false` if there were no listeners for the event
    /// - `Err` if an error occurred during emission
    fn do_emit(this: This<JSObject>, key: EventKey, args: Rest<JSValue>) -> JSResult<bool> {
        let target = this.borrow::<Self>()?;
        let events = target.get_event_emitter();
        let mut is_empty = false;
        let has = events.do_emit(this.0.clone(), key.clone(), args.0, &mut is_empty);
        if is_empty {
            target.on_event_changed(key, false)?;
        }
        has
    }

    fn dispatch_event(this: This<JSObject>, event: JSValue) -> JSResult<bool> {
        if let Some(obj) = event.clone().into_object() {
            let event_type = match obj.get::<_, String>("type") {
                Ok(t) => t,
                Err(_) => return Ok(true),
            };

            let key = EventKey::String(event_type);
            Self::do_emit(this, key, Rest(vec![event]))?;
        }
        Ok(true)
    }

    fn get_max_listeners(this: This<JSObject>) -> JSResult<u32> {
        let target = this.borrow::<Self>()?;
        let events = target.get_event_emitter();
        Ok(events.get_max_listeners())
    }

    fn set_max_listeners(this: This<JSObject>, num: u32) -> JSResult<JSObject> {
        let target = this.borrow::<Self>()?;
        let events = target.get_event_emitter();
        events.set_max_listeners(num);
        Ok(this.0.clone())
    }

    /// Takes the raw argument list rather than `Optional<EventKey>` because
    /// `Optional` folds an explicit `undefined` into "omitted". Node clears
    /// every listener only when `arguments.length === 0`; an explicit
    /// `undefined` names the event `"undefined"`, as `on(undefined, fn)` does.
    fn remove_all_listeners(this: This<JSObject>, args: Rest<JSValue>) -> JSResult<()> {
        let key = match args.0.into_iter().next() {
            Some(value) => Some(value.to_rust::<EventKey>()?),
            None => None,
        };
        let target = this.borrow::<Self>()?;
        let events = target.get_event_emitter();
        events.remove_all_listeners(&this.context(), key)?;
        Ok(())
    }

    fn listener_count(
        this: This<JSObject>,
        key: EventKey,
        listener: Optional<JSFunc>,
    ) -> JSResult<u32> {
        let target = this.borrow::<Self>()?;
        let events = target.get_event_emitter();
        events.listener_count(&this.context(), key, listener.0)
    }
}

impl EventEmitterInner {
    fn find(&self, ctx: &JSContext, key: &EventKey) -> Option<usize> {
        self.listeners
            .iter()
            .position(|(stored, _)| stored.matches(ctx, key))
    }
}

impl EventEmitter {
    fn lock(&self) -> JSResult<std::sync::MutexGuard<'_, EventEmitterInner>> {
        self.inner
            .lock()
            .map_err(|_| HostError::new(rong::error::E_INTERNAL, "EventEmitter is poisoned").into())
    }

    /// Returns whether this emitter currently has any listeners for `key`.
    pub fn has_listeners(&self, ctx: &JSContext, key: &EventKey) -> bool {
        self.lock()
            .map(|events| {
                events
                    .find(ctx, key)
                    .is_some_and(|index| !events.listeners[index].1.is_empty())
            })
            .unwrap_or(false)
    }

    /// Returns the first listener function for the given event key, or None if no listeners exist
    pub fn get_listener(&self, ctx: &JSContext, key: &EventKey) -> Option<JSFunc> {
        let events = self.lock().ok()?;
        let index = events.find(ctx, key)?;
        events.listeners[index].1.front()?.get(ctx)
    }

    /// Adds an event listener, held by `owner`: the emitter's JS object.
    ///
    /// # Returns
    /// Returns a JSResult<bool> indicating if this is a new event type
    ///
    /// # Errors
    /// Returns an error if the listener count exceeds the maximum limit
    fn add_listener(
        &self,
        owner: &JSObject,
        key: EventKey,
        listener: JSFunc,
        prepend: bool,
        once: bool,
    ) -> JSResult<bool> {
        let ctx = owner.context();
        let mut events = self.lock()?;
        let index = events.find(&ctx, &key);
        let current_len = index.map_or(0, |index| events.listeners[index].1.len());

        if current_len as u32 >= events.max_listener {
            let warning = format!(
                "EventEmitter overflow: {} listeners added. Use setMaxListeners() to increase limit",
                current_len + 1,
            );
            return Err(HostError::new(rong::error::E_INVALID_STATE, warning).into());
        }

        let listener = EventListener {
            listener: Held::new(owner, listener)?,
            once,
        };
        let index = match index {
            Some(index) => index,
            None => {
                events
                    .listeners
                    .push((StoredKey::new(owner, key)?, VecDeque::new()));
                events.listeners.len() - 1
            }
        };
        let listeners = &mut events.listeners[index].1;
        if prepend {
            listeners.push_front(listener);
        } else {
            listeners.push_back(listener);
        }

        Ok(current_len == 0)
    }

    fn remove_listener(&self, ctx: &JSContext, key: EventKey, listener: JSFunc) {
        let Ok(mut events) = self.lock() else {
            return;
        };
        if let Some(index) = events.find(ctx, &key) {
            events.listeners[index]
                .1
                .retain(|held| !held.is(ctx, &listener));
        }
    }

    fn event_names(&self, ctx: &JSContext) -> JSResult<Vec<EventKey>> {
        let events = self.lock()?;
        Ok(events
            .listeners
            .iter()
            .filter_map(|(key, _)| key.key(ctx))
            .collect())
    }

    fn do_emit(
        &self,
        this: JSObject,
        key: EventKey,
        args: Vec<JSValue>,
        is_empty: &mut bool,
    ) -> JSResult<bool> {
        let ctx = this.context();
        // Snapshot the listeners so callback execution does not hold the lock.
        let snapshot: Vec<EventListener> = {
            let events = self.lock()?;
            match events.find(&ctx, &key) {
                Some(index) if !events.listeners[index].1.is_empty() => {
                    events.listeners[index].1.iter().cloned().collect()
                }
                _ => return Ok(false),
            }
        };

        let mut fired_once: Vec<JSFunc> = Vec::new();
        let mut outcome = Ok(true);

        // Execute callbacks without holding the mutex to avoid deadlocks when listeners mutate state.
        for listener in &snapshot {
            let Some(function) = listener.get(&ctx) else {
                continue;
            };
            if listener.once {
                fired_once.push(function.clone());
            }

            // Propagate exceptions to JS (throw/reject).
            if let Err(e) = function.call::<_, ()>(Some(this.clone()), (args.clone(),)) {
                outcome = Err(e);
                break;
            }
        }

        let mut events = self.lock()?;
        match events.find(&ctx, &key) {
            Some(index) => {
                let listeners = &mut events.listeners[index].1;
                if !fired_once.is_empty() {
                    listeners.retain(|held| !fired_once.iter().any(|f| held.is(&ctx, f)));
                }
                if listeners.is_empty() {
                    events.listeners.remove(index);
                    *is_empty = true;
                }
            }
            None => *is_empty = true,
        }

        outcome
    }

    fn remove_all_listeners(&self, ctx: &JSContext, key: Option<EventKey>) -> JSResult<()> {
        let mut events = self.lock()?;
        match key {
            Some(key) => {
                if let Some(index) = events.find(ctx, &key) {
                    events.listeners.remove(index);
                }
            }
            None => events.listeners.clear(),
        }
        Ok(())
    }

    fn listener_count(
        &self,
        ctx: &JSContext,
        key: EventKey,
        listener: Option<JSFunc>,
    ) -> JSResult<u32> {
        let events = self.lock()?;
        let count = match events.find(ctx, &key) {
            Some(index) => {
                let listeners = &events.listeners[index].1;
                match listener {
                    Some(listener) => listeners.iter().filter(|l| l.is(ctx, &listener)).count(),
                    None => listeners.len(),
                }
            }
            None => 0,
        };
        Ok(count as _)
    }

    pub fn set_max_listeners(&self, max: u32) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.max_listener = max;
        }
    }

    pub fn get_max_listeners(&self) -> u32 {
        self.inner
            .lock()
            .map(|guard| guard.max_listener)
            .unwrap_or(10)
    }
}

/// Represents an event emitter that follows the Node.js EventEmitter pattern.
///
/// This struct provides an implementation of the event emitter pattern,
/// allowing objects to emit named events that cause listener functions to be called.
///
/// # Key Features
/// - Thread-safe event handling through internal Mutex
/// - Support for multiple listeners per event
/// - Configurable maximum number of listeners
/// - Once-only event listeners
#[js_class]
pub struct EventEmitter {
    inner: Rc<Mutex<EventEmitterInner>>,
}

struct EventEmitterInner {
    /// In the order event names were first added.
    listeners: Vec<(StoredKey, VecDeque<EventListener>)>,
    max_listener: u32,
}

impl Default for EventEmitter {
    fn default() -> Self {
        Self {
            inner: Rc::new(Mutex::new(EventEmitterInner {
                listeners: Vec::new(),
                max_listener: 10,
            })),
        }
    }
}

#[js_class]
impl EventEmitter {
    #[js_method(constructor)]
    pub fn new() -> Self {
        Self::default()
    }
}

impl Emitter for EventEmitter {
    fn get_event_emitter(&self) -> EventEmitter {
        self.clone()
    }
}
