use crate::{JSVMValue, jsvm};
use rong_core::{JSArrayBufferOps, JSTypeOf, JSValueImpl, SharedBytes};
use std::ptr;
use std::slice;

impl JSArrayBufferOps for JSVMValue {
    /// Create an ArrayBuffer by copying existing data
    fn from_bytes(ctx: &Self::Context, bytes: &[u8]) -> Self {
        let _scope = crate::scope::OpScope::enter(ctx.to_raw());
        unsafe {
            let mut buffer_data: *mut std::ffi::c_void = ptr::null_mut();
            let mut array_buffer: jsvm::JSVM_Value = ptr::null_mut();

            let status = jsvm::OH_JSVM_CreateArraybuffer(
                ctx.to_raw(),
                bytes.len(),
                &mut buffer_data,
                &mut array_buffer,
            );

            if status == jsvm::JSVM_Status_JSVM_OK {
                // Copy data into the buffer (skip for empty buffers where buffer_data may be null)
                if !bytes.is_empty() && !buffer_data.is_null() {
                    std::ptr::copy_nonoverlapping(
                        bytes.as_ptr(),
                        buffer_data as *mut u8,
                        bytes.len(),
                    );
                }
                JSVMValue::from_owned_raw(ctx.to_raw(), array_buffer).with_object()
            } else {
                Self::create_undefined(ctx)
            }
        }
    }

    /// Create an ArrayBuffer from an existing Vec without copying (zero-copy)
    fn from_vec(ctx: &Self::Context, vec: Vec<u8>) -> Self {
        // JSVM doesn't provide a direct zero-copy API like JavaScriptCore
        // For now, we'll copy the data using the standard API
        // In a real implementation, we might need to use external backing store
        Self::from_bytes(ctx, &vec)
    }

    /// The backing store comes from JSVM's allocator (V8 may require that) and has no
    /// deleter, so the env keeps the engine's handle until it is destroyed.
    fn new_shared(ctx: &Self::Context, len: usize) -> (Self, Option<SharedBytes>) {
        let _scope = crate::scope::OpScope::enter(ctx.to_raw());
        let Some(inner) = crate::context::context_guard_from_env(ctx.to_raw()) else {
            return (Self::create_undefined(ctx), None);
        };
        unsafe {
            let mut data: *mut std::ffi::c_void = ptr::null_mut();
            let status = jsvm::OH_JSVM_AllocateArrayBufferBackingStoreData(
                len,
                jsvm::JSVM_InitializedFlag_JSVM_ZERO_INITIALIZED,
                &mut data,
            );
            let Some(data) = std::ptr::NonNull::new(data.cast::<u8>())
                .filter(|_| status == jsvm::JSVM_Status_JSVM_OK)
            else {
                return (Self::create_undefined(ctx), None);
            };
            let bytes = SharedBytes::from_raw_parts(data, len, free_backing_store);
            let mut array_buffer: jsvm::JSVM_Value = ptr::null_mut();
            let status = jsvm::OH_JSVM_CreateArrayBufferFromBackingStoreData(
                ctx.to_raw(),
                bytes.as_ptr().cast(),
                len,
                0,
                len,
                &mut array_buffer,
            );
            if status != jsvm::JSVM_Status_JSVM_OK {
                return (Self::create_undefined(ctx), None);
            }
            inner.keep_alive(bytes.clone());
            (
                JSVMValue::from_owned_raw(ctx.to_raw(), array_buffer).with_object(),
                Some(bytes),
            )
        }
    }

    /// Get the byte length of the ArrayBuffer
    fn length(&self) -> usize {
        let _scope = crate::scope::OpScope::enter(self.env);
        if !self.is_array_buffer() {
            return 0;
        }

        unsafe {
            let value = self.resolve_handle();
            let mut data: *mut std::ffi::c_void = ptr::null_mut();
            let mut byte_length: usize = 0;

            let status =
                jsvm::OH_JSVM_GetArraybufferInfo(self.env, value, &mut data, &mut byte_length);

            if status == jsvm::JSVM_Status_JSVM_OK {
                byte_length
            } else {
                0
            }
        }
    }

    /// Get a safe slice view of the ArrayBuffer's data
    fn as_slice(&self) -> &[u8] {
        let _scope = crate::scope::OpScope::enter(self.env);
        if !self.is_array_buffer() {
            return &[];
        }

        unsafe {
            let value = self.resolve_handle();
            let mut data: *mut std::ffi::c_void = ptr::null_mut();
            let mut byte_length: usize = 0;

            let status =
                jsvm::OH_JSVM_GetArraybufferInfo(self.env, value, &mut data, &mut byte_length);

            if status == jsvm::JSVM_Status_JSVM_OK && !data.is_null() {
                slice::from_raw_parts(data as *const u8, byte_length)
            } else {
                &[]
            }
        }
    }

    /// Get a mutable slice view of the ArrayBuffer's data
    fn as_mut_slice(&mut self) -> &mut [u8] {
        let _scope = crate::scope::OpScope::enter(self.env);
        if !self.is_array_buffer() {
            return &mut [];
        }

        unsafe {
            let value = self.resolve_handle();
            let mut data: *mut std::ffi::c_void = ptr::null_mut();
            let mut byte_length: usize = 0;

            let status =
                jsvm::OH_JSVM_GetArraybufferInfo(self.env, value, &mut data, &mut byte_length);

            if status == jsvm::JSVM_Status_JSVM_OK && !data.is_null() {
                slice::from_raw_parts_mut(data as *mut u8, byte_length)
            } else {
                &mut []
            }
        }
    }
}

unsafe fn free_backing_store(data: *mut u8, _len: usize) {
    // SAFETY: allocated by `OH_JSVM_AllocateArrayBufferBackingStoreData` in `new_shared`.
    unsafe { jsvm::OH_JSVM_FreeArrayBufferBackingStoreData(data.cast()) };
}
