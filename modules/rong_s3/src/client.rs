use crate::config::{EndpointOwner, S3Config, S3ConfigOverlay};
use crate::file::{S3File, resolve_body};
use crate::namespace::S3Namespace;
use crate::protocol;
use crate::sigv4::s3_error;
use crate::types::{
    S3ClientListOptions, S3ClientOptions, S3ClientPresignOptions, S3ClientWriteOptions,
    S3ListResult, S3StatResult, list_max_keys, presign_expiration,
};
use rong::function::*;
use rong::*;
use std::borrow::Cow;
use std::rc::Rc;

/// S3-compatible object storage client.
#[js_class]
pub struct S3Client {
    pub(crate) config: Rc<S3Config>,
    namespace: S3Namespace,
    endpoint_owner: EndpointOwner,
}

impl S3Client {
    /// Create an unnamespaced host-configured client with locked configuration.
    pub fn new(config: S3Config) -> Self {
        Self {
            config: config.into_rc(),
            namespace: S3Namespace::None,
            endpoint_owner: EndpointOwner::Host,
        }
    }

    /// Apply a fixed object-key namespace to this host-configured client.
    pub fn with_namespace(mut self, prefix: impl Into<String>) -> JSResult<Self> {
        self.namespace = S3Namespace::fixed(prefix)?;
        Ok(self)
    }

    /// Resolve this client's object-key namespace for each network-capable operation.
    /// Lazy `S3File` references retain the resolver and resolve it when used.
    pub fn with_namespace_resolver<F>(mut self, resolver: F) -> Self
    where
        F: Fn(&JSContext) -> JSResult<String> + 'static,
    {
        self.namespace = S3Namespace::dynamic(resolver);
        self
    }

    /// Convert this host-configured client into an injectable JavaScript object.
    /// Required classes are registered without exposing their constructors.
    pub fn into_js_object(self, ctx: &JSContext) -> JSResult<JSObject> {
        crate::register_s3_classes(ctx)?;
        Ok(Class::lookup::<Self>(ctx)?.instance(self))
    }

    fn resolved_namespace<'a>(&'a self, ctx: &JSContext) -> JSResult<Option<Cow<'a, str>>> {
        self.namespace.resolve(ctx)
    }

    /// The config of one call. A host's client takes none of the script's, even if an accessor or
    /// a proxy got it past [`Self::reject_config_override`].
    fn config_for<T: S3ConfigOverlay>(&self, options: Option<&T>) -> Rc<S3Config> {
        match options {
            Some(options) if self.endpoint_owner == EndpointOwner::Script => {
                self.config.merge_options(Some(options)).into_rc()
            }
            _ => self.config.clone(),
        }
    }

    fn reject_config_override(
        &self,
        options: &Optional<JSObject>,
        allowed_non_config_keys: &[&str],
    ) -> JSResult<()> {
        if self.endpoint_owner == EndpointOwner::Script {
            return Ok(());
        }

        let Some(obj) = options.0.as_ref() else {
            return Ok(());
        };

        for key in [
            "accessKeyId",
            "secretAccessKey",
            "sessionToken",
            "region",
            "endpoint",
            "bucket",
            "acl",
            "virtualHostedStyle",
        ] {
            if obj.has_property(key)? {
                return Err(HostError::new(
                    "E_INVALID_ARG",
                    format!("Cannot override S3 config field '{key}' on a host-injected S3Client"),
                )
                .with_name("TypeError")
                .into());
            }
        }

        for key in obj.keys_as::<String>()? {
            if !allowed_non_config_keys.contains(&key.as_str()) {
                return Err(HostError::new(
                    "E_INVALID_ARG",
                    format!("Option '{key}' is not allowed on a host-injected S3Client"),
                )
                .with_name("TypeError")
                .into());
            }
        }

        Ok(())
    }
}

fn typed_options<T>(options: &Optional<JSObject>) -> JSResult<Option<T>>
where
    T: FromJSValue<JSEngineValue>,
{
    options
        .0
        .as_ref()
        .map(|object| {
            let ctx = object.context();
            T::from_js_value(&ctx, object.clone().into_js_value())
        })
        .transpose()
}

/// S3-compatible object-storage client.
#[js_class]
impl S3Client {
    /// Construct a client from explicit options or the process environment.
    #[js_method(constructor)]
    fn js_new(options: Optional<S3ClientOptions>) -> JSResult<Self> {
        let config = S3Config::from_options(options.0);
        Ok(Self {
            config: config.into_rc(),
            namespace: S3Namespace::None,
            endpoint_owner: EndpointOwner::Script,
        })
    }

    /// Lazy file reference — no network request.
    #[js_method(
        ts_return = "S3File",
        ts_params = "path: string, options?: S3ClientOptions"
    )]
    fn file(
        &self,
        ctx: JSContext,
        path: String,
        options: Optional<JSObject>,
    ) -> JSResult<JSObject> {
        self.reject_config_override(&options, &[])?;
        let options = typed_options::<S3ClientOptions>(&options)?;
        let config = self.config_for(options.as_ref());
        let file = S3File::create(config, self.endpoint_owner, self.namespace.clone(), path);
        Ok(Class::lookup::<S3File>(&ctx)?.instance(file))
    }

    /// Write an object and return the number of bytes uploaded.
    #[js_method(
        ts_params = "path: string, data: string | ArrayBuffer | Uint8Array, options?: S3WriteOptions & S3ClientOptions"
    )]
    async fn write(
        &self,
        ctx: JSContext,
        path: String,
        data: JSValue,
        options: Optional<JSObject>,
    ) -> JSResult<f64> {
        self.reject_config_override(&options, &["type"])?;
        let options = typed_options::<S3ClientWriteOptions>(&options)?;
        let namespace = self.resolved_namespace(&ctx)?;
        let path = S3Namespace::apply_key(namespace.as_deref(), &path)?;
        let config = self.config_for(options.as_ref());
        config.validate_credentials()?;
        let (content_bytes, content_type) = resolve_body(&data)?;
        let len = content_bytes.len();
        let ct = if let Some(ref options) = options {
            options.content_type.as_deref().or(content_type)
        } else {
            content_type
        };
        let ct_str = ct.unwrap_or("application/octet-stream");

        protocol::put_object(&config, self.endpoint_owner, &path, content_bytes, ct_str).await?;
        Ok(len as f64)
    }

    /// Delete an object.
    #[js_method]
    async fn delete(&self, ctx: JSContext, path: String) -> JSResult<()> {
        let namespace = self.resolved_namespace(&ctx)?;
        let path = S3Namespace::apply_key(namespace.as_deref(), &path)?;
        protocol::delete_object(&self.config, self.endpoint_owner, &path).await
    }

    /// Delete an object (alias of `delete`).
    #[js_method]
    async fn unlink(&self, ctx: JSContext, path: String) -> JSResult<()> {
        Self::delete(self, ctx, path).await
    }

    /// Test whether an object exists.
    #[js_method]
    async fn exists(&self, ctx: JSContext, path: String) -> JSResult<bool> {
        let namespace = self.resolved_namespace(&ctx)?;
        let path = S3Namespace::apply_key(namespace.as_deref(), &path)?;
        Ok(
            protocol::head_object(&self.config, self.endpoint_owner, &path)
                .await?
                .is_some(),
        )
    }

    /// Return an object's size in bytes.
    #[js_method]
    async fn size(&self, ctx: JSContext, path: String) -> JSResult<f64> {
        let namespace = self.resolved_namespace(&ctx)?;
        let path = S3Namespace::apply_key(namespace.as_deref(), &path)?;
        let head = protocol::head_object(&self.config, self.endpoint_owner, &path)
            .await?
            .ok_or_else(|| s3_error(format!("HEAD {path}: HTTP 404 (Not Found)")))?;
        Ok(head.content_length as f64)
    }

    /// Read object metadata without downloading its body.
    #[js_method]
    async fn stat(&self, ctx: JSContext, path: String) -> JSResult<S3StatResult> {
        let namespace = self.resolved_namespace(&ctx)?;
        let path = S3Namespace::apply_key(namespace.as_deref(), &path)?;
        let head = protocol::head_object(&self.config, self.endpoint_owner, &path)
            .await?
            .ok_or_else(|| s3_error(format!("HEAD {path}: HTTP 404 (Not Found)")))?;

        Ok(S3StatResult {
            etag: head.etag,
            last_modified: head.last_modified,
            size: head.content_length as f64,
            content_type: head.content_type,
        })
    }

    /// Generate a presigned object URL.
    #[js_method(ts_params = "path: string, options?: S3PresignOptions & S3ClientOptions")]
    async fn presign(
        &self,
        ctx: JSContext,
        path: String,
        options: Optional<JSObject>,
    ) -> JSResult<String> {
        self.reject_config_override(&options, &["expiresIn", "method"])?;
        let options = typed_options::<S3ClientPresignOptions>(&options)?;
        let namespace = self.resolved_namespace(&ctx)?;
        let path = S3Namespace::apply_key(namespace.as_deref(), &path)?;
        let config = self.config_for(options.as_ref());

        let expires_in = presign_expiration(options.as_ref().and_then(|o| o.expires_in))?;
        let method = options
            .as_ref()
            .and_then(|o| o.method.as_deref())
            .unwrap_or("GET");

        protocol::presign(&config, &path, method, expires_in)
    }

    /// List objects in the configured bucket.
    #[js_method(ts_params = "options?: S3ListOptions & S3ClientOptions")]
    async fn list(&self, ctx: JSContext, options: Optional<JSObject>) -> JSResult<S3ListResult> {
        self.reject_config_override(&options, &["prefix", "maxKeys", "startAfter"])?;
        let options = typed_options::<S3ClientListOptions>(&options)?;
        let namespace = self.resolved_namespace(&ctx)?;
        let config = self.config_for(options.as_ref());

        let user_prefix = options
            .as_ref()
            .and_then(|o| o.prefix.as_deref())
            .unwrap_or("");
        let prefix = S3Namespace::apply(namespace.as_deref(), user_prefix);
        let max_keys = list_max_keys(options.as_ref().and_then(|o| o.max_keys))?;
        let start_after = options
            .as_ref()
            .and_then(|o| o.start_after.as_deref())
            .map(|s| S3Namespace::apply(namespace.as_deref(), s));

        protocol::list_objects(
            &config,
            self.endpoint_owner,
            namespace.as_deref(),
            &prefix,
            start_after.as_deref(),
            max_keys,
        )
        .await
    }
}
