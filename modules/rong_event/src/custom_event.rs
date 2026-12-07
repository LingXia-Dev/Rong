use rong::{function::*, *};

use super::Event;

/// CustomEvent constructor options
#[derive(FromJSObject, Default)]
pub struct CustomEventOptions {
    #[js_default]
    pub bubbles: bool,
    #[js_default]
    pub cancelable: bool,
    #[js_default]
    pub composed: bool,
    pub detail: Option<JSValue>,
}

/// Represents a custom event object
#[js_class]
pub struct CustomEvent {
    /// Held by this event's JS object: a detail that refers back to it, or to
    /// its global, must not keep either alive.
    detail: Option<Held<JSValue>>,
    event: Event,
}

#[js_class]
impl CustomEvent {
    #[js_method(constructor)]
    fn constructor(
        ctx: JSContext,
        type_: Coerced<String>,
        options: Optional<CustomEventOptions>,
    ) -> JSResult<JSObject> {
        let type_ = type_.0;
        let opts = options.0.unwrap_or_default();

        // Create Event with the same options
        use super::event::EventOptions;
        let event_opts = EventOptions {
            bubbles: opts.bubbles,
            cancelable: opts.cancelable,
            composed: opts.composed,
        };

        let event = Class::lookup::<Self>(&ctx)?.instance(Self {
            detail: None,
            event: Event::new(Coerced(type_), Optional(Some(event_opts))),
        });
        if let Some(detail) = opts.detail {
            event.borrow_mut::<Self>()?.detail = Some(Held::new(&event, detail)?);
        }
        Ok(event)
    }

    // Returns the custom data
    #[js_method(getter)]
    fn detail(&self, ctx: JSContext) -> JSResult<Option<JSValue>> {
        Ok(match &self.detail {
            Some(detail) => detail.get(&ctx)?,
            None => None,
        })
    }

    // Delegate Event methods
    #[js_method(getter, rename = "type")]
    fn type_(&self) -> String {
        self.event.type_()
    }

    #[js_method(getter)]
    fn bubbles(&self) -> bool {
        self.event.bubbles()
    }

    #[js_method(getter)]
    fn cancelable(&self) -> bool {
        self.event.cancelable()
    }

    #[js_method(getter)]
    fn composed(&self) -> bool {
        self.event.composed()
    }
}
