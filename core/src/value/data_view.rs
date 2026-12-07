//! The bytes of a `DataView`, for modules that take any `BufferSource`.
//!
//! A `DataView` is an `ArrayBufferView` but not a typed array, and the engines
//! offer no common way to read one, so its own getters are called instead.

use crate::{
    HostError, JSArrayBuffer, JSArrayBufferOps, JSContext, JSContextImpl, JSFunc, JSObject,
    JSObjectOps, JSResult, JSValueImpl, Source,
};

struct DataViewGetters<V: JSValueImpl> {
    buffer: JSFunc<V>,
    byte_offset: JSFunc<V>,
    byte_length: JSFunc<V>,
}

const GETTERS: &str = "(() => {
    const d = Object.getOwnPropertyDescriptors(DataView.prototype);
    return { buffer: d.buffer.get, byteOffset: d.byteOffset.get, byteLength: d.byteLength.get };
})()";

/// Captures `DataView.prototype`'s getters for [`data_view_bytes`]. Call it
/// from a module's `init`, before application code runs, so a replaced
/// property cannot misreport a view. Calling it again does nothing.
pub fn install_data_view_access<C>(ctx: &JSContext<C>) -> JSResult<()>
where
    C: JSContextImpl,
    C::Value: JSObjectOps + 'static,
{
    if ctx.get_state::<DataViewGetters<C::Value>>().is_some() {
        return Ok(());
    }
    let getters: JSObject<C::Value> = ctx.eval(Source::from_bytes(GETTERS))?;
    ctx.set_state(DataViewGetters {
        buffer: getters.get("buffer")?,
        byte_offset: getters.get("byteOffset")?,
        byte_length: getters.get("byteLength")?,
    });
    Ok(())
}

/// The bytes `object` covers if it is a `DataView`, honouring its offset and
/// length; `None` for any other object. Needs [`install_data_view_access`].
pub fn data_view_bytes<V>(object: &JSObject<V>) -> JSResult<Option<Vec<u8>>>
where
    V: JSObjectOps + JSArrayBufferOps + 'static,
{
    let ctx = object.context();
    let getters = ctx.get_state::<DataViewGetters<V>>().ok_or_else(|| {
        HostError::new(
            crate::error::E_INVALID_STATE,
            "DataView access is not installed in this context",
        )
    })?;
    // The getters' brand check throws for anything but a DataView.
    let Ok(buffer) = getters
        .buffer
        .call::<_, JSObject<V>>(Some(object.clone()), ())
    else {
        return Ok(None);
    };
    let Some(buffer) = JSArrayBuffer::from_object(buffer) else {
        return Ok(None);
    };
    let offset = getters
        .byte_offset
        .call::<_, f64>(Some(object.clone()), ())? as usize;
    let length = getters
        .byte_length
        .call::<_, f64>(Some(object.clone()), ())? as usize;
    let bytes = offset
        .checked_add(length)
        .and_then(|end| buffer.as_slice().get(offset..end))
        .ok_or_else(|| {
            HostError::new(
                crate::error::E_OUT_OF_RANGE,
                "DataView exceeds its ArrayBuffer",
            )
            .with_name("RangeError")
        })?;
    Ok(Some(bytes.to_vec()))
}
