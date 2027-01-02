use crate::sigv4::missing_credentials_error;
use rong::*;
use std::rc::Rc;

pub(crate) trait S3ConfigOverlay {
    fn apply_to_config(&self, config: &mut S3Config);
}

/// Who chose where a client connects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EndpointOwner {
    /// The host's network guard is asked before each request.
    Script,
    Host,
}

/// S3 configuration: credentials + bucket + endpoint.
#[derive(Clone, Debug)]
pub struct S3Config {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
    pub region: String,
    pub endpoint: Option<String>,
    pub bucket: String,
    pub acl: Option<String>,
    pub virtual_hosted_style: bool,
}

impl Default for S3Config {
    fn default() -> Self {
        Self {
            access_key_id: String::new(),
            secret_access_key: String::new(),
            session_token: None,
            region: "us-east-1".to_string(),
            endpoint: None,
            bucket: String::new(),
            acl: None,
            virtual_hosted_style: false,
        }
    }
}

impl S3Config {
    /// Build config from typed JS options.
    pub(crate) fn from_options<T: S3ConfigOverlay>(options: Option<T>) -> Self {
        let mut config = Self::default();
        if let Some(options) = options {
            options.apply_to_config(&mut config);
        }
        config
    }

    /// Overlay typed JS options on top of this config. Only provided fields are overwritten.
    pub(crate) fn merge_options<T: S3ConfigOverlay>(&self, options: Option<&T>) -> Self {
        let mut config = self.clone();
        if let Some(options) = options {
            options.apply_to_config(&mut config);
        }
        config
    }

    /// Validate required S3 credentials and bucket name before issuing or signing a request.
    pub(crate) fn validate_credentials(&self) -> JSResult<()> {
        if self.access_key_id.is_empty() || self.secret_access_key.is_empty() {
            return Err(missing_credentials_error(
                "S3 credentials are required. Pass accessKeyId and secretAccessKey in the options object.",
            ));
        }
        if self.bucket.is_empty() {
            return Err(missing_credentials_error(
                "S3 bucket name is required. Pass bucket in the options object.",
            ));
        }
        Ok(())
    }

    pub(crate) fn effective_region(&self) -> &str {
        let trimmed = self.region.trim();
        if trimmed.is_empty() {
            "us-east-1"
        } else {
            trimmed
        }
    }

    pub fn into_rc(self) -> Rc<S3Config> {
        Rc::new(self)
    }
}
