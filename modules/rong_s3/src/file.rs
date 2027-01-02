use crate::config::{EndpointOwner, S3Config};
use crate::namespace::S3Namespace;
use crate::protocol;
use crate::sigv4::s3_error;
use crate::types::{S3PresignOptions, S3StatResult, S3WriteOptions, presign_expiration};
use bytes::Bytes;
use rong::function::*;
use rong::*;
use std::rc::Rc;

fn type_error(msg: impl Into<String>) -> RongJSError {
    HostError::new(rong::error::E_TYPE, msg)
        .with_name("TypeError")
        .into()
}

fn sanitize_offset(val: f64) -> u64 {
    if !val.is_finite() || val <= 0.0 {
        0
    } else if val >= u64::MAX as f64 {
        u64::MAX
    } else {
        val as u64
    }
}

/// Lazy reference to an S3 object. No network request on creation.
#[js_class]
pub struct S3File {
    config: Rc<S3Config>,
    endpoint_owner: EndpointOwner,
    namespace: S3Namespace,
    path: String,
    display_name: String,
    range_start: Option<u64>,
    range_end: Option<u64>,
}

/// Lazy reference to an S3 object. No network request on creation.
#[js_class]
impl S3File {
    #[js_method(constructor, private)]
    fn new() -> JSResult<Self> {
        rong::illegal_constructor(
            "S3File cannot be constructed directly. Use S3Client.file() instead.",
        )
    }

    pub(crate) fn create(
        config: Rc<S3Config>,
        endpoint_owner: EndpointOwner,
        namespace: S3Namespace,
        path: String,
    ) -> Self {
        Self {
            config,
            endpoint_owner,
            namespace,
            display_name: path.clone(),
            path,
            range_start: None,
            range_end: None,
        }
    }

    fn resolved_key(&self, ctx: &JSContext) -> JSResult<String> {
        let namespace = self.namespace.resolve(ctx)?;
        S3Namespace::apply_key(namespace.as_deref(), &self.path)
    }

    fn byte_range(&self) -> Option<(u64, Option<u64>)> {
        match (self.range_start, self.range_end) {
            (None, None) => None,
            (start, end) => Some((start.unwrap_or(0), end)),
        }
    }

    /// Object key as exposed by this reference.
    #[js_method(getter)]
    fn name(&self) -> String {
        self.display_name.clone()
    }

    /// S3 objects don't have synchronous size — use stat() instead.
    #[js_method(getter)]
    fn size(&self) -> f64 {
        f64::NAN
    }

    /// Download the object as UTF-8 text.
    #[js_method]
    async fn text(&self, ctx: JSContext) -> JSResult<String> {
        let key = self.resolved_key(&ctx)?;
        let bytes =
            protocol::get_object(&self.config, self.endpoint_owner, &key, self.byte_range())
                .await?;
        String::from_utf8(bytes.to_vec()).map_err(|e| s3_error(format!("invalid UTF-8: {e}")))
    }

    /// Download and parse the object as JSON.
    #[js_method]
    async fn json(&self, ctx: JSContext) -> JSResult<JSValue> {
        let text = Self::text(self, ctx.clone()).await?;
        let obj = JSObject::from_json_string(&ctx, &text)?;
        Ok(JSValue::from_rust(&ctx, obj))
    }

    /// Download the object as an ArrayBuffer.
    #[js_method(ts_return = "ArrayBuffer")]
    async fn bytes(&self, ctx: JSContext) -> JSResult<JSValue> {
        let key = self.resolved_key(&ctx)?;
        let data = protocol::get_object(&self.config, self.endpoint_owner, &key, self.byte_range())
            .await?;
        let ab = JSArrayBuffer::from_bytes(&ctx, &data)
            .map_err(|e| s3_error(format!("ArrayBuffer: {e}")))?;
        Ok(JSValue::from_rust(&ctx, ab))
    }

    /// Download the object as an ArrayBuffer (alias of `bytes`).
    #[js_method(rename = "arrayBuffer", ts_return = "ArrayBuffer")]
    async fn array_buffer(&self, ctx: JSContext) -> JSResult<JSValue> {
        Self::bytes(self, ctx).await
    }

    /// Write data to this S3 object.
    #[js_method(ts_params = "data: string | ArrayBuffer | Uint8Array, options?: S3WriteOptions")]
    async fn write(
        &self,
        ctx: JSContext,
        data: JSValue,
        options: Optional<S3WriteOptions>,
    ) -> JSResult<f64> {
        let key = self.resolved_key(&ctx)?;
        self.config.validate_credentials()?;
        let (content_bytes, content_type) = resolve_body(&data)?;
        let len = content_bytes.len();
        let ct = if let Some(ref opts) = options.0 {
            opts.content_type.as_deref().or(content_type)
        } else {
            content_type
        };
        let ct_str = ct.unwrap_or("application/octet-stream");

        protocol::put_object(
            &self.config,
            self.endpoint_owner,
            &key,
            content_bytes,
            ct_str,
        )
        .await?;
        Ok(len as f64)
    }

    /// Delete this object.
    #[js_method]
    async fn delete(&self, ctx: JSContext) -> JSResult<()> {
        let key = self.resolved_key(&ctx)?;
        protocol::delete_object(&self.config, self.endpoint_owner, &key).await
    }

    /// Delete this object (alias of `delete`).
    #[js_method]
    async fn unlink(&self, ctx: JSContext) -> JSResult<()> {
        Self::delete(self, ctx).await
    }

    /// Test whether this object exists.
    #[js_method]
    async fn exists(&self, ctx: JSContext) -> JSResult<bool> {
        let key = self.resolved_key(&ctx)?;
        Ok(
            protocol::head_object(&self.config, self.endpoint_owner, &key)
                .await?
                .is_some(),
        )
    }

    /// Read object metadata without downloading its body.
    #[js_method]
    async fn stat(&self, ctx: JSContext) -> JSResult<S3StatResult> {
        let key = self.resolved_key(&ctx)?;
        let head = protocol::head_object(&self.config, self.endpoint_owner, &key)
            .await?
            .ok_or_else(|| s3_error(format!("HEAD {key}: HTTP 404 (Not Found)")))?;

        Ok(S3StatResult {
            etag: head.etag,
            last_modified: head.last_modified,
            size: head.content_length as f64,
            content_type: head.content_type,
        })
    }

    /// Generate a presigned URL.
    #[js_method]
    async fn presign(
        &self,
        ctx: JSContext,
        options: Optional<S3PresignOptions>,
    ) -> JSResult<String> {
        let key = self.resolved_key(&ctx)?;
        let expires_in = presign_expiration(options.0.as_ref().and_then(|o| o.expires_in))?;
        let method = options
            .0
            .as_ref()
            .and_then(|o| o.method.as_deref())
            .unwrap_or("GET");

        protocol::presign(&self.config, &key, method, expires_in)
    }

    /// Create a lazy reference to a byte range of this object.
    #[js_method(ts_return = "S3File")]
    fn slice(&self, ctx: JSContext, start: f64, end: Optional<f64>) -> JSResult<JSObject> {
        let rel_start = sanitize_offset(start);
        let base_start = self.range_start.unwrap_or(0);
        let abs_start = base_start.saturating_add(rel_start);
        let abs_start = match self.range_end {
            Some(base_end) => abs_start.min(base_end),
            None => abs_start,
        };

        let abs_end = match (end.0.map(sanitize_offset), self.range_end) {
            (Some(rel_end), Some(base_end)) => {
                Some(base_start.saturating_add(rel_end).min(base_end))
            }
            (Some(rel_end), None) => Some(base_start.saturating_add(rel_end)),
            (None, Some(base_end)) => Some(base_end),
            (None, None) => None,
        };

        let file = S3File {
            config: self.config.clone(),
            endpoint_owner: self.endpoint_owner,
            namespace: self.namespace.clone(),
            path: self.path.clone(),
            display_name: self.display_name.clone(),
            range_start: Some(abs_start),
            range_end: abs_end,
        };
        let obj = Class::lookup::<S3File>(&ctx)?.instance(file);
        Ok(obj)
    }
}

/// Resolve a JS value to bytes + optional content type.
pub(crate) fn resolve_body(data: &JSValue) -> JSResult<(Bytes, Option<&'static str>)> {
    if data.is_string() {
        let s: String = data
            .clone()
            .to_rust()
            .map_err(|_| type_error("invalid string"))?;
        return Ok((
            Bytes::from(s.into_bytes()),
            Some("text/plain;charset=utf-8"),
        ));
    }
    if data.is_array_buffer() {
        let ab: JSArrayBuffer = data
            .clone()
            .to_rust()
            .map_err(|_| type_error("invalid ArrayBuffer"))?;
        return Ok((Bytes::copy_from_slice(ab.as_bytes()), None));
    }
    if let Some(obj) = data.clone().into_object()
        && let Some(ta) = AnyJSTypedArray::from_object(obj)
        && let Some(bytes) = ta.as_bytes()
    {
        return Ok((Bytes::copy_from_slice(bytes), None));
    }
    Err(type_error(
        "data must be a string, ArrayBuffer, or Uint8Array",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reversed_range_produces_empty_bounds() {
        let file = S3File {
            config: Rc::new(S3Config::default()),
            endpoint_owner: EndpointOwner::Script,
            namespace: S3Namespace::None,
            path: "object".to_string(),
            display_name: "object".to_string(),
            range_start: Some(5),
            range_end: Some(2),
        };

        assert_eq!(file.byte_range(), Some((5, Some(2))));
    }
}
