use crate::AbortSignal;
use rong::{function::*, *};

#[js_class]
pub struct AbortController {
    /// The one JS object for this controller's signal, held by the
    /// controller's: `signal` returns it every time, as the platform requires.
    signal: Option<Held<JSObject>>,
}

#[js_class]
impl AbortController {
    #[js_method(constructor)]
    fn constructor(ctx: JSContext) -> JSResult<JSObject> {
        let controller = Class::lookup::<Self>(&ctx)?.instance(Self { signal: None });
        let signal = AbortSignal::create(&ctx)?;
        controller.borrow_mut::<Self>()?.signal = Some(Held::new(&controller, signal)?);
        Ok(controller)
    }

    fn signal_object(&self, ctx: &JSContext) -> JSResult<JSObject> {
        self.signal
            .as_ref()
            .and_then(|signal| signal.get(ctx).transpose())
            .transpose()?
            .ok_or_else(|| {
                HostError::new(
                    rong::error::E_INVALID_STATE,
                    "AbortController has no signal",
                )
                .into()
            })
    }

    #[js_method(getter)]
    fn signal(&self, ctx: JSContext) -> JSResult<JSObject> {
        self.signal_object(&ctx)
    }

    #[js_method]
    fn abort(&self, ctx: JSContext, reason: Optional<JSValue>) -> JSResult<()> {
        let signal = self.signal_object(&ctx)?;
        {
            let abort = signal.borrow::<AbortSignal>()?;
            if abort.aborted() {
                //only once
                return Ok(());
            }
            abort.store_reason(
                &signal,
                reason.0.unwrap_or_else(|| JSValue::undefined(&ctx)),
            )?;
        }
        AbortSignal::broadcast_abort(&ctx, This(signal))
    }
}
