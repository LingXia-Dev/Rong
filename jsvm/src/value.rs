use crate::context::{JSVMContextInner, context_guard_from_env, vm_of_env};
use crate::scope::VmScope;
use crate::{JSVMContext, jsvm};
use rong_core::{
    JSContextImpl, JSErrorFactory, JSRawContext, JSTypeOf, JSValueImpl, RongJSError,
    impl_js_converter,
};
use std::hash::Hash;
use std::ptr;
use std::rc::Rc;

mod array;
mod array_buffer;
mod object;
mod proxy;
mod typed_array;
mod valuetype;

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub(crate) enum JSVMValueType {
    Object,
    Error,
    Exception,
    Other,
}

/// A JSVM value owned by Rust.
///
/// `value` is a handle scoped to the native call that created it: once that
/// call returns, its slot is reused for other values. Every read therefore
/// goes through `reference`, taken at creation while the handle is still valid,
/// or, for a primitive kept by value, makes a fresh handle from `primitive`.
pub struct JSVMValue {
    value: jsvm::JSVM_Value,
    env: jsvm::JSVM_Env,
    value_type: JSVMValueType,
    reference: Option<jsvm::JSVM_Ref>,
    primitive: Option<Primitive>,
    // Keeps the env alive until this value has deleted its reference.
    context_guard: Option<Rc<JSVMContextInner>>,
}

impl PartialEq for JSVMValue {
    fn eq(&self, other: &Self) -> bool {
        if self.env != other.env && self.vm() != other.vm() {
            return false;
        }
        let _scope = crate::scope::OpScope::enter(self.env);
        unsafe {
            let lhs = self.resolve_handle();
            let rhs = other.resolve_handle();
            let mut result = false;
            let status = jsvm::OH_JSVM_StrictEquals(self.env, lhs, rhs, &mut result);
            status == jsvm::JSVM_Status_JSVM_OK && result
        }
    }
}

// JSVM has no identity hash and handles differ per read, so only the env is
// stable across values that `eq` (StrictEquals) treats as equal.
impl Hash for JSVMValue {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (self.env as usize).hash(state);
    }
}

/// A primitive whose value is all there is to keep, so it needs no
/// persistent reference: reads make a fresh handle from it.
#[derive(Clone, Copy)]
enum Primitive {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
}

impl Primitive {
    fn of(env: jsvm::JSVM_Env, value: jsvm::JSVM_Value) -> Option<Self> {
        if value.is_null() {
            return None;
        }
        unsafe {
            let mut kind: jsvm::JSVM_ValueType = jsvm::JSVM_ValueType_JSVM_UNDEFINED;
            if jsvm::OH_JSVM_Typeof(env, value, &mut kind) != jsvm::JSVM_Status_JSVM_OK {
                return None;
            }
            match kind {
                jsvm::JSVM_ValueType_JSVM_UNDEFINED => Some(Self::Undefined),
                jsvm::JSVM_ValueType_JSVM_NULL => Some(Self::Null),
                jsvm::JSVM_ValueType_JSVM_BOOLEAN => {
                    let mut b = false;
                    (jsvm::OH_JSVM_GetValueBool(env, value, &mut b) == jsvm::JSVM_Status_JSVM_OK)
                        .then_some(Self::Bool(b))
                }
                jsvm::JSVM_ValueType_JSVM_NUMBER => {
                    let mut n = 0.0;
                    (jsvm::OH_JSVM_GetValueDouble(env, value, &mut n) == jsvm::JSVM_Status_JSVM_OK)
                        .then_some(Self::Number(n))
                }
                _ => None,
            }
        }
    }

    fn handle(self, env: jsvm::JSVM_Env) -> jsvm::JSVM_Value {
        let mut value: jsvm::JSVM_Value = ptr::null_mut();
        unsafe {
            match self {
                Self::Undefined => jsvm::OH_JSVM_GetUndefined(env, &mut value),
                Self::Null => jsvm::OH_JSVM_GetNull(env, &mut value),
                Self::Bool(b) => jsvm::OH_JSVM_GetBoolean(env, b, &mut value),
                Self::Number(n) => jsvm::OH_JSVM_CreateDouble(env, n, &mut value),
            };
        }
        value
    }
}

impl JSVMValue {
    pub(crate) fn new(env: jsvm::JSVM_Env, value: jsvm::JSVM_Value) -> Self {
        Self {
            env,
            value,
            value_type: JSVMValueType::Other,
            reference: None,
            primitive: Primitive::of(env, value),
            context_guard: context_guard_from_env(env),
        }
        .protect()
    }

    fn vm(&self) -> jsvm::JSVM_VM {
        vm_of_env(self.env, self.context_guard.as_deref())
    }

    pub(crate) fn with_exception(mut self) -> Self {
        self.value_type = JSVMValueType::Exception;
        self
    }

    pub(crate) fn with_object(mut self) -> Self {
        self.value_type = JSVMValueType::Object;
        self
    }

    pub(crate) fn with_error(mut self) -> Self {
        self.value_type = JSVMValueType::Error;
        self
    }

    pub(crate) fn _is_err(&self) -> bool {
        self.value_type == JSVMValueType::Error
    }

    pub(crate) fn _is_exception(&self) -> bool {
        self.value_type == JSVMValueType::Exception
    }

    pub(crate) fn _is_object(&self) -> bool {
        self.value_type == JSVMValueType::Object
    }

    /// The JS type of a primitive kept by value, known without a JSVM call.
    pub(crate) fn primitive_type(&self) -> Option<jsvm::JSVM_ValueType> {
        self.primitive.map(|p| match p {
            Primitive::Undefined => jsvm::JSVM_ValueType_JSVM_UNDEFINED,
            Primitive::Null => jsvm::JSVM_ValueType_JSVM_NULL,
            Primitive::Bool(_) => jsvm::JSVM_ValueType_JSVM_BOOLEAN,
            Primitive::Number(_) => jsvm::JSVM_ValueType_JSVM_NUMBER,
        })
    }

    fn pending_exception_or_type_error(&self, message: &str) -> Self {
        unsafe {
            let mut exception: jsvm::JSVM_Value = ptr::null_mut();
            jsvm::OH_JSVM_GetAndClearLastException(self.env, &mut exception);
            if !exception.is_null() {
                return Self::from_owned_raw(self.env, exception).with_exception();
            }
        }

        let ctx = <JSVMContext as JSContextImpl>::from_borrowed_raw(self.env);
        ctx.new_error("TypeError", message, None).with_exception()
    }

    pub(crate) fn reflect_set(&self, key: jsvm::JSVM_Value, value: jsvm::JSVM_Value) -> Self {
        unsafe {
            let mut global: jsvm::JSVM_Value = ptr::null_mut();
            let mut reflect: jsvm::JSVM_Value = ptr::null_mut();
            let mut set: jsvm::JSVM_Value = ptr::null_mut();

            let status = jsvm::OH_JSVM_GetGlobal(self.env, &mut global);
            if status != jsvm::JSVM_Status_JSVM_OK {
                return self.pending_exception_or_type_error("Failed to get global object");
            }
            let status = jsvm::OH_JSVM_GetNamedProperty(
                self.env,
                global,
                c"Reflect".as_ptr() as _,
                &mut reflect,
            );
            if status != jsvm::JSVM_Status_JSVM_OK {
                return self.pending_exception_or_type_error("Failed to get Reflect");
            }
            let status =
                jsvm::OH_JSVM_GetNamedProperty(self.env, reflect, c"set".as_ptr() as _, &mut set);
            if status != jsvm::JSVM_Status_JSVM_OK {
                return self.pending_exception_or_type_error("Failed to get Reflect.set");
            }

            let args = [self.resolve_handle(), key, value];
            let mut result: jsvm::JSVM_Value = ptr::null_mut();
            let status = jsvm::OH_JSVM_CallFunction(
                self.env,
                reflect,
                set,
                args.len(),
                args.as_ptr(),
                &mut result,
            );
            if status != jsvm::JSVM_Status_JSVM_OK {
                return self.pending_exception_or_type_error("Failed to set JavaScript property");
            }

            let mut was_set = false;
            let status = jsvm::OH_JSVM_GetValueBool(self.env, result, &mut was_set);
            if status != jsvm::JSVM_Status_JSVM_OK {
                return self
                    .pending_exception_or_type_error("Failed to read JavaScript property result");
            }
            if !was_set {
                return self.pending_exception_or_type_error("Failed to set JavaScript property");
            }

            Self::create_undefined(&<JSVMContext as JSContextImpl>::from_borrowed_raw(self.env))
        }
    }

    /// Takes the persistent reference this value reads through; a no-op once taken.
    fn protect(mut self) -> Self {
        if self.reference.is_some() || self.primitive.is_some() || self.value.is_null() {
            return self;
        }
        unsafe {
            let mut ref_value: jsvm::JSVM_Ref = ptr::null_mut();
            let status = jsvm::OH_JSVM_CreateReference(self.env, self.value, 1, &mut ref_value);
            if status == jsvm::JSVM_Status_JSVM_OK {
                self.reference = Some(ref_value);
            } else {
                report_refused_reference(status);
            }
        }
        self
    }

    /// Returns a handle valid in the current scope, read through the reference.
    /// Only a value JSVM refused a reference for falls back to its creation
    /// handle, which is valid only inside the native call that created it.
    pub(crate) fn resolve_handle(&self) -> jsvm::JSVM_Value {
        if let Some(primitive) = self.primitive {
            return primitive.handle(self.env);
        }
        if let Some(reference) = self.reference {
            unsafe {
                let mut value: jsvm::JSVM_Value = ptr::null_mut();
                let status = jsvm::OH_JSVM_GetReferenceValue(self.env, reference, &mut value);
                if status == jsvm::JSVM_Status_JSVM_OK && !value.is_null() {
                    return value;
                }
            }
        }
        self.value
    }
}

/// Without a reference a value reads its creation handle, which is reused
/// once its native call returns. JSVM (V8 13.2) references every value type,
/// so say so loudly if some JSVM version does not.
fn report_refused_reference(status: jsvm::JSVM_Status) {
    static REPORTED: std::sync::Once = std::sync::Once::new();
    REPORTED.call_once(|| {
        crate::hilog::warn(&format!(
            "[JSVM] OH_JSVM_CreateReference refused a value (status {status}); \
             it is readable only inside the native call that created it"
        ));
    });
}

impl Drop for JSVMValue {
    fn drop(&mut self) {
        let Some(reference) = self.reference else {
            return;
        };
        // A finalizer can drop a value of another VM. Deleting a reference
        // needs no handles, and the env may be past its last handle scope.
        let vm = self.vm();
        let _scope;
        if !VmScope::is_current(vm) {
            let Some(scope) = VmScope::open(vm, || self.context_guard.is_some()) else {
                return;
            };
            _scope = scope;
        }
        unsafe {
            jsvm::OH_JSVM_DeleteReference(self.env, reference);
        }
    }
}

impl JSRawContext for JSVMValue {
    type RawContext = jsvm::JSVM_Env;
}

impl JSValueImpl for JSVMValue {
    type RawValue = jsvm::JSVM_Value;
    type Context = JSVMContext;

    fn in_handle_scope<R>(
        ctx: &<Self::Context as JSContextImpl>::RawContext,
        f: impl FnOnce() -> R,
    ) -> R {
        let _scope = crate::scope::OpScope::enter(*ctx);
        f()
    }

    fn in_new_handle_scope<R>(
        ctx: &<Self::Context as JSContextImpl>::RawContext,
        f: impl FnOnce() -> R,
    ) -> R {
        let _scope = crate::scope::OpScope::enter_new(*ctx);
        f()
    }

    fn from_borrowed_raw(
        ctx: <Self::Context as JSContextImpl>::RawContext,
        value: Self::RawValue,
    ) -> Self {
        JSVMValue::new(ctx, value)
    }

    // A JSVM handle dies with the native call that made it, so an owned value
    // needs a reference just like a borrowed one.
    fn from_owned_raw(
        ctx: <Self::Context as JSContextImpl>::RawContext,
        value: Self::RawValue,
    ) -> Self {
        JSVMValue::new(ctx, value)
    }

    fn into_raw_value(self) -> Self::RawValue {
        let value = self.resolve_handle();
        // A resolved local handle remains valid for the active native callback;
        // release our persistent reference instead of leaking it.
        drop(self);
        value
    }

    /// The creation handle; valid only inside the native call that made the
    /// value. Use `raw_value_for_api` to pass the value to JSVM.
    fn as_raw_value(&self) -> &Self::RawValue {
        &self.value
    }

    fn raw_value_for_api(&self) -> Self::RawValue {
        self.resolve_handle()
    }

    fn as_raw_context(&self) -> &<Self::Context as JSContextImpl>::RawContext {
        &self.env
    }

    fn create_null(ctx: &Self::Context) -> Self {
        let _scope = crate::scope::OpScope::enter(ctx.to_raw());
        let env = ctx.to_raw();
        unsafe {
            let mut null_value: jsvm::JSVM_Value = ptr::null_mut();
            jsvm::OH_JSVM_GetNull(env, &mut null_value);
            Self::from_owned_raw(env, null_value)
        }
    }

    fn create_undefined(ctx: &Self::Context) -> Self {
        let _scope = crate::scope::OpScope::enter(ctx.to_raw());
        let env = ctx.to_raw();
        unsafe {
            let mut undefined_value: jsvm::JSVM_Value = ptr::null_mut();
            jsvm::OH_JSVM_GetUndefined(env, &mut undefined_value);
            Self::from_owned_raw(env, undefined_value)
        }
    }

    fn from_json_str(ctx: &Self::Context, str: &str) -> Self {
        let _scope = crate::scope::OpScope::enter(ctx.to_raw());
        let env = ctx.to_raw();
        unsafe {
            let mut json_string: jsvm::JSVM_Value = ptr::null_mut();
            let status = jsvm::OH_JSVM_CreateStringUtf8(
                env,
                str.as_ptr().cast(),
                str.len(),
                &mut json_string,
            );

            if status == jsvm::JSVM_Status_JSVM_OK {
                let mut result: jsvm::JSVM_Value = ptr::null_mut();
                let status = jsvm::OH_JSVM_JsonParse(env, json_string, &mut result);

                if status == jsvm::JSVM_Status_JSVM_OK {
                    Self::from_owned_raw(env, result)
                } else {
                    // JSON parse failed — retrieve and return the pending exception
                    // so the caller can handle it as an error.
                    let mut exception: jsvm::JSVM_Value = ptr::null_mut();
                    jsvm::OH_JSVM_GetAndClearLastException(env, &mut exception);
                    if !exception.is_null() {
                        JSVMValue::from_owned_raw(env, exception).with_exception()
                    } else {
                        Self::create_undefined(ctx)
                    }
                }
            } else {
                Self::create_undefined(ctx)
            }
        }
    }

    fn create_symbol(ctx: &Self::Context, description: &str) -> Self {
        let _scope = crate::scope::OpScope::enter(ctx.to_raw());
        let env = ctx.to_raw();
        unsafe {
            // First create a string for the description
            let mut desc_string: jsvm::JSVM_Value = ptr::null_mut();
            let status = jsvm::OH_JSVM_CreateStringUtf8(
                env,
                description.as_ptr().cast(),
                description.len(),
                &mut desc_string,
            );

            if status == jsvm::JSVM_Status_JSVM_OK {
                let mut symbol_value: jsvm::JSVM_Value = ptr::null_mut();
                let status = jsvm::OH_JSVM_CreateSymbol(env, desc_string, &mut symbol_value);

                if status == jsvm::JSVM_Status_JSVM_OK {
                    Self::from_owned_raw(env, symbol_value)
                } else {
                    Self::create_undefined(ctx)
                }
            } else {
                Self::create_undefined(ctx)
            }
        }
    }

    fn create_date(ctx: &Self::Context, epoch_ms: f64) -> Self {
        let _scope = crate::scope::OpScope::enter(ctx.to_raw());
        let env = ctx.to_raw();
        unsafe {
            let mut date_value: jsvm::JSVM_Value = ptr::null_mut();
            let status = jsvm::OH_JSVM_CreateDate(env, epoch_ms, &mut date_value);
            if status == jsvm::JSVM_Status_JSVM_OK {
                Self::from_owned_raw(env, date_value).with_object()
            } else {
                Self::create_undefined(ctx)
            }
        }
    }
}

impl Clone for JSVMValue {
    fn clone(&self) -> Self {
        if self.primitive.is_some() {
            return JSVMValue {
                value: self.value,
                env: self.env,
                value_type: self.value_type,
                reference: None,
                primitive: self.primitive,
                context_guard: self.context_guard.clone(),
            };
        }
        let _scope = crate::scope::OpScope::enter(self.env);
        // Each clone owns its own reference to the value the original reads now.
        let mut cloned = JSVMValue::new(self.env, self.resolve_handle());
        cloned.value_type = self.value_type;
        cloned
    }
}

impl_js_converter!(
    JSVMValue,
    bool,
    |ctx, value| unsafe {
        let mut bool_value: jsvm::JSVM_Value = ptr::null_mut();
        let status = jsvm::OH_JSVM_GetBoolean(ctx, value, &mut bool_value);
        if status == jsvm::JSVM_Status_JSVM_OK {
            bool_value
        } else {
            ptr::null_mut()
        }
    },
    |env, value, result: *mut bool| unsafe {
        let mut bool_result = false;
        let status = jsvm::OH_JSVM_GetValueBool(env, value, &mut bool_result);
        if status == jsvm::JSVM_Status_JSVM_OK {
            *result = bool_result;
            0
        } else {
            -1
        }
    }
);

impl_js_converter!(
    JSVMValue,
    i32,
    |ctx, value| unsafe {
        let mut number_value: jsvm::JSVM_Value = ptr::null_mut();
        let status = jsvm::OH_JSVM_CreateInt32(ctx, value, &mut number_value);
        if status == jsvm::JSVM_Status_JSVM_OK {
            number_value
        } else {
            ptr::null_mut()
        }
    },
    |env, value, result: &mut i32| unsafe {
        let mut int_result = 0i32;
        let status = jsvm::OH_JSVM_GetValueInt32(env, value, &mut int_result);
        if status == jsvm::JSVM_Status_JSVM_OK {
            *result = int_result;
            0
        } else {
            -1
        }
    }
);

impl_js_converter!(
    JSVMValue,
    f64,
    |ctx, value| unsafe {
        let mut number_value: jsvm::JSVM_Value = ptr::null_mut();
        let status = jsvm::OH_JSVM_CreateDouble(ctx, value, &mut number_value);
        if status == jsvm::JSVM_Status_JSVM_OK {
            number_value
        } else {
            ptr::null_mut()
        }
    },
    |env, value, result: &mut f64| unsafe {
        let mut double_result = 0.0f64;
        let status = jsvm::OH_JSVM_GetValueDouble(env, value, &mut double_result);
        if status == jsvm::JSVM_Status_JSVM_OK {
            *result = double_result;
            0
        } else {
            -1
        }
    }
);

/// UTF-16 code units as a USVString: one U+FFFD per lone surrogate. ASCII,
/// the common case, skips the per-character decode.
fn utf16_to_string(units: &[u16]) -> String {
    if units.iter().all(|&unit| unit < 0x80) {
        let bytes: Vec<u8> = units.iter().map(|&unit| unit as u8).collect();
        // SAFETY: every byte is ASCII.
        return unsafe { String::from_utf8_unchecked(bytes) };
    }
    String::from_utf16_lossy(units)
}

impl_js_converter!(
    JSVMValue,
    &str,
    String,
    |ctx, value: &str| unsafe {
        let mut string_value: jsvm::JSVM_Value = ptr::null_mut();
        let status = jsvm::OH_JSVM_CreateStringUtf8(
            ctx,
            value.as_ptr() as *const std::ffi::c_char,
            value.len(),
            &mut string_value,
        );
        if status == jsvm::JSVM_Status_JSVM_OK {
            string_value
        } else {
            ptr::null_mut()
        }
    },
    |env, value, result: *mut String| unsafe {
        // Coerce to string first so non-string values (numbers, booleans, etc.) work
        let mut string_value: jsvm::JSVM_Value = value;
        let mut value_type: jsvm::JSVM_ValueType = jsvm::JSVM_ValueType_JSVM_UNDEFINED;
        jsvm::OH_JSVM_Typeof(env, value, &mut value_type);
        if value_type != jsvm::JSVM_ValueType_JSVM_STRING {
            let status = jsvm::OH_JSVM_CoerceToString(env, value, &mut string_value);
            if status != jsvm::JSVM_Status_JSVM_OK {
                // `ToString` threw (a Symbol, a throwing `toString`): fail like the
                // other engines, and clear the exception so later JSVM calls work.
                let mut is_pending = false;
                jsvm::OH_JSVM_IsExceptionPending(env, &mut is_pending);
                if is_pending {
                    let mut exception: jsvm::JSVM_Value = ptr::null_mut();
                    jsvm::OH_JSVM_GetAndClearLastException(env, &mut exception);
                }
                return -1;
            }
        }

        // Read UTF-16 code units so a lone surrogate becomes exactly one
        // U+FFFD, as USVString conversion requires.
        let mut length: usize = 0;
        let status =
            jsvm::OH_JSVM_GetValueStringUtf16(env, string_value, ptr::null_mut(), 0, &mut length);
        if status != jsvm::JSVM_Status_JSVM_OK {
            return -1;
        }
        if length == 0 {
            *result = String::new();
            return 0;
        }

        let mut buffer = vec![0u16; length + 1];
        let mut written: usize = 0;
        let status = jsvm::OH_JSVM_GetValueStringUtf16(
            env,
            string_value,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut written,
        );
        if status != jsvm::JSVM_Status_JSVM_OK {
            return -1;
        }
        buffer.truncate(written);
        *result = utf16_to_string(&buffer);
        0
    }
);

impl_js_converter!(
    JSVMValue,
    u32,
    |ctx, value| unsafe {
        let mut number_value: jsvm::JSVM_Value = ptr::null_mut();
        let status = jsvm::OH_JSVM_CreateUint32(ctx, value, &mut number_value);
        if status == jsvm::JSVM_Status_JSVM_OK {
            number_value
        } else {
            ptr::null_mut()
        }
    },
    |env, value, result: &mut u32| unsafe {
        let mut uint_result = 0u32;
        let status = jsvm::OH_JSVM_GetValueUint32(env, value, &mut uint_result);
        if status == jsvm::JSVM_Status_JSVM_OK {
            *result = uint_result;
            0
        } else {
            -1
        }
    }
);

impl_js_converter!(
    JSVMValue,
    i64,
    |ctx, value| unsafe {
        // For values within JavaScript safe integer range, use regular number
        // JavaScript safe integer range: -(2^53 - 1) to (2^53 - 1)
        const JS_MAX_SAFE_INTEGER: i64 = (1i64 << 53) - 1;
        const JS_MIN_SAFE_INTEGER: i64 = -JS_MAX_SAFE_INTEGER;

        if (JS_MIN_SAFE_INTEGER..=JS_MAX_SAFE_INTEGER).contains(&value) {
            let mut result: jsvm::JSVM_Value = ptr::null_mut();
            let status = jsvm::OH_JSVM_CreateDouble(ctx, value as f64, &mut result);
            if status == jsvm::JSVM_Status_JSVM_OK {
                result
            } else {
                ptr::null_mut()
            }
        } else {
            let mut bigint_value: jsvm::JSVM_Value = ptr::null_mut();
            let status = jsvm::OH_JSVM_CreateBigintInt64(ctx, value, &mut bigint_value);
            if status == jsvm::JSVM_Status_JSVM_OK {
                bigint_value
            } else {
                ptr::null_mut()
            }
        }
    },
    |env, value, result: &mut i64| unsafe {
        let mut int64_result = 0i64;
        let mut lossless = false;
        let status =
            jsvm::OH_JSVM_GetValueBigintInt64(env, value, &mut int64_result, &mut lossless);
        if status == jsvm::JSVM_Status_JSVM_OK {
            *result = int64_result;
            0
        } else {
            // Fallback to number conversion
            let mut double_result = 0.0f64;
            let status = jsvm::OH_JSVM_GetValueDouble(env, value, &mut double_result);
            if status == jsvm::JSVM_Status_JSVM_OK {
                *result = double_result as i64;
                0
            } else {
                -1
            }
        }
    }
);

impl_js_converter!(
    JSVMValue,
    u64,
    |ctx, value| unsafe {
        // For values within JavaScript safe integer range, use regular number
        // JavaScript safe integer range: 0 to (2^53 - 1) for unsigned
        const JS_MAX_SAFE_INTEGER: u64 = (1u64 << 53) - 1;

        if value <= JS_MAX_SAFE_INTEGER {
            let mut result: jsvm::JSVM_Value = ptr::null_mut();
            let status = jsvm::OH_JSVM_CreateDouble(ctx, value as f64, &mut result);
            if status == jsvm::JSVM_Status_JSVM_OK {
                result
            } else {
                ptr::null_mut()
            }
        } else {
            let mut bigint_value: jsvm::JSVM_Value = ptr::null_mut();
            let status = jsvm::OH_JSVM_CreateBigintUint64(ctx, value, &mut bigint_value);
            if status == jsvm::JSVM_Status_JSVM_OK {
                bigint_value
            } else {
                ptr::null_mut()
            }
        }
    },
    |env, value, result: &mut u64| unsafe {
        let mut uint64_result = 0u64;
        let mut lossless = false;
        let status =
            jsvm::OH_JSVM_GetValueBigintUint64(env, value, &mut uint64_result, &mut lossless);
        if status == jsvm::JSVM_Status_JSVM_OK {
            *result = uint64_result;
            0
        } else {
            // Fallback to number conversion
            let mut double_result = 0.0f64;
            let status = jsvm::OH_JSVM_GetValueDouble(env, value, &mut double_result);
            if status == jsvm::JSVM_Status_JSVM_OK {
                *result = double_result as u64;
                0
            } else {
                -1
            }
        }
    }
);
