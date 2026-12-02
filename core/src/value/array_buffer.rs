use crate::{
    FromJSValue, HostError, IntoJSValue, JSContext, JSObject, JSObjectOps, JSResult, JSTypeOf,
    JSValue, JSValueImpl, JSValueMapper, TypedArrayElement,
};

use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::AtomicU32;

pub struct JSArrayBuffer<V: JSValueImpl> {
    inner: JSObject<V>,
}

impl<V: JSValueImpl> Deref for JSArrayBuffer<V> {
    type Target = JSObject<V>;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl<V: JSValueImpl> DerefMut for JSArrayBuffer<V> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

impl<V: JSValueImpl> Clone for JSArrayBuffer<V> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<V> IntoJSValue<V> for JSArrayBuffer<V>
where
    V: JSValueImpl,
{
    fn into_js_value(self, _ctx: &JSContext<V::Context>) -> JSValue<V> {
        self.inner.into_js_value()
    }
}

impl<V> FromJSValue<V> for JSArrayBuffer<V>
where
    V: JSTypeOf,
{
    fn from_js_value(ctx: &JSContext<V::Context>, value: JSValue<V>) -> JSResult<Self> {
        if value.is_array_buffer() {
            Ok(Self {
                inner: JSObject::from_js_value(ctx, value)?,
            })
        } else {
            Err(HostError::type_mismatch("an ArrayBuffer", value.type_of().to_string()).into())
        }
    }
}

/// Trait for JavaScript array buffer operations.
pub trait JSArrayBufferOps: JSValueImpl {
    /// Create an ArrayBuffer by copying existing data.
    fn from_bytes(ctx: &Self::Context, bytes: &[u8]) -> Self;

    /// Create an ArrayBuffer from an existing Vec without copying when possible.
    fn from_vec(ctx: &Self::Context, vec: Vec<u8>) -> Self;

    /// Get the byte length of the ArrayBuffer.
    fn length(&self) -> usize;

    /// Get a safe slice view of the ArrayBuffer's data.
    fn as_slice(&self) -> &[u8];

    /// Get a mutable slice view of the ArrayBuffer's data.
    fn as_mut_slice(&mut self) -> &mut [u8];

    /// Create an ArrayBuffer over `len` (> 0) new zeroed bytes that the host also holds.
    /// The engine keeps its own handle to the memory, released when it frees the buffer.
    fn new_shared(ctx: &Self::Context, len: usize) -> (Self, Option<SharedBytes>);
}

/// Memory shared between an ArrayBuffer and the host. Any thread may write it through
/// the atomic accessors while script runs; it stays valid until the engine and every
/// host handle have released it, so it outlives a dropped context or runtime.
#[derive(Clone)]
pub struct SharedBytes(Arc<SharedBlock>);

struct SharedBlock {
    ptr: NonNull<u8>,
    len: usize,
    free: unsafe fn(*mut u8, usize),
}

// SAFETY: the block is plain memory; the host touches it only through atomics.
unsafe impl Send for SharedBlock {}
unsafe impl Sync for SharedBlock {}

impl Drop for SharedBlock {
    fn drop(&mut self) {
        // SAFETY: the last handle is gone; `free` pairs with the allocator of `ptr`.
        unsafe { (self.free)(self.ptr.as_ptr(), self.len) }
    }
}

const SHARED_ALIGN: usize = 16;

unsafe fn free_zeroed(ptr: *mut u8, len: usize) {
    let layout = std::alloc::Layout::from_size_align(len, SHARED_ALIGN).expect("layout");
    // SAFETY: allocated by `SharedBytes::zeroed` with this layout.
    unsafe { std::alloc::dealloc(ptr, layout) }
}

impl SharedBytes {
    /// `len` (> 0) zeroed bytes from the Rust allocator, aligned for any typed array.
    pub fn zeroed(len: usize) -> Option<Self> {
        let layout = std::alloc::Layout::from_size_align(len, SHARED_ALIGN).ok()?;
        if len == 0 {
            return None;
        }
        // SAFETY: `layout` has a non-zero size.
        let ptr = NonNull::new(unsafe { std::alloc::alloc_zeroed(layout) })?;
        Some(Self(Arc::new(SharedBlock {
            ptr,
            len,
            free: free_zeroed,
        })))
    }

    /// Adopt `len` zeroed bytes from an engine's own allocator, released by `free`.
    ///
    /// # Safety
    /// `ptr` must be valid for `len` bytes, aligned to at least 4, zeroed, owned by no one else,
    /// and `free(ptr, len)` must release it.
    pub unsafe fn from_raw_parts(
        ptr: NonNull<u8>,
        len: usize,
        free: unsafe fn(*mut u8, usize),
    ) -> Self {
        Self(Arc::new(SharedBlock { ptr, len, free }))
    }

    pub fn len(&self) -> usize {
        self.0.len
    }

    pub fn is_empty(&self) -> bool {
        self.0.len == 0
    }

    /// Start of the memory, for an engine to view without copying.
    pub fn as_ptr(&self) -> *mut u8 {
        self.0.ptr.as_ptr()
    }

    /// The `index`th 32-bit word, as script sees it through a `Uint32Array` from offset 0.
    pub fn u32_at(&self, index: usize) -> &AtomicU32 {
        assert!(
            index < self.0.len / 4,
            "word {index} is outside {} bytes",
            self.0.len
        );
        // SAFETY: in bounds and 4-aligned (see `from_raw_parts`); script races these
        // words as it would a SharedArrayBuffer.
        unsafe { AtomicU32::from_ptr(self.0.ptr.as_ptr().cast::<u32>().add(index)) }
    }

    /// A handle for an engine's deallocator context.
    pub fn into_raw(self) -> *mut std::ffi::c_void {
        Box::into_raw(Box::new(self)).cast()
    }

    /// Release a handle from [`Self::into_raw`].
    ///
    /// # Safety
    /// `raw` came from `into_raw` and is released once.
    pub unsafe fn from_raw(raw: *mut std::ffi::c_void) -> Self {
        // SAFETY: per the contract above.
        *unsafe { Box::from_raw(raw.cast::<Self>()) }
    }
}

impl<V> JSArrayBuffer<V>
where
    V: JSObjectOps + JSArrayBufferOps,
{
    /// Create a new ArrayBuffer by copying the provided bytes.
    pub fn from_bytes(ctx: &JSContext<V::Context>, bytes: &[u8]) -> JSResult<Self> {
        let value = V::from_bytes(ctx.as_ref(), bytes);
        value.try_map(|value| Self::from_js_value(ctx, JSValue::from_raw(ctx, value)))?
    }

    /// Create a new ArrayBuffer from owned bytes.
    pub fn from_bytes_owned<B: Into<Vec<u8>>>(
        ctx: &JSContext<V::Context>,
        data: B,
    ) -> JSResult<Self> {
        let value = V::from_vec(ctx.as_ref(), data.into());
        value.try_map(|value| Self::from_js_value(ctx, JSValue::from_raw(ctx, value)))?
    }

    /// An ArrayBuffer over `len` (> 0) new zeroed bytes, and the host's handle to them.
    /// The host may write the memory from any thread; see [`SharedBytes`].
    pub fn new_shared(ctx: &JSContext<V::Context>, len: usize) -> JSResult<(Self, SharedBytes)> {
        if len == 0 {
            return Err(HostError::new(
                crate::error::E_INVALID_ARG,
                "a shared ArrayBuffer needs at least one byte",
            )
            .into());
        }
        let (value, bytes) = V::new_shared(ctx.as_ref(), len);
        let buffer =
            value.try_map(|value| Self::from_js_value(ctx, JSValue::from_raw(ctx, value)))??;
        let bytes = bytes.ok_or_else(|| {
            HostError::new(
                crate::error::E_INTERNAL,
                "the engine could not share ArrayBuffer memory",
            )
        })?;
        Ok((buffer, bytes))
    }

    /// Get the byte length of the ArrayBuffer.
    pub fn len(&self) -> usize {
        self.as_value().length()
    }

    /// Check if the ArrayBuffer is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Get a safe slice view of the ArrayBuffer's data.
    pub fn as_slice(&self) -> &[u8] {
        self.as_value().as_slice()
    }

    /// Get a reference to the ArrayBuffer's raw bytes.
    pub fn as_bytes(&self) -> &[u8] {
        self.as_slice()
    }

    /// Get a mutable slice view of the ArrayBuffer's data.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        self.as_mut_value().as_mut_slice()
    }

    /// Get a slice of the ArrayBuffer from start to end.
    pub fn slice(&self, start: usize, end: usize) -> &[u8] {
        &self.as_slice()[start..end]
    }

    /// Copy the contents of the ArrayBuffer into a new Vec.
    pub fn to_vec(&self) -> Vec<u8> {
        self.as_slice().to_vec()
    }

    /// Compute how many `T` elements this buffer can represent when aligned.
    pub fn element_count<T>(&self) -> JSResult<usize>
    where
        T: TypedArrayElement,
    {
        if !self.len().is_multiple_of(T::BYTES_PER_ELEMENT) {
            return Err(HostError::typed_array_alignment_error().into());
        }

        Ok(self.len() / T::BYTES_PER_ELEMENT)
    }

    /// Validate if the given byte offset is properly aligned for `T`.
    pub fn validate_alignment<T>(&self, offset: usize) -> bool
    where
        T: TypedArrayElement,
    {
        offset.is_multiple_of(T::BYTES_PER_ELEMENT)
    }

    /// Construct a JSArrayBuffer from a JSObject if it is an ArrayBuffer.
    pub fn from_object(obj: JSObject<V>) -> Option<Self> {
        if obj.as_value().is_array_buffer() {
            Some(Self { inner: obj })
        } else {
            None
        }
    }
}

// blanket implementing.
impl<V: JSValueImpl> crate::function::JSParameterType for JSArrayBuffer<V> {}
