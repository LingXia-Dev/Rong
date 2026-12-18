use crate::config::S3Config;
use bytes::Bytes;
use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use http::header::{self, HeaderName, HeaderValue};
use http::{Method, Request as HttpRequest, Uri};
use http_body_util::{BodyExt, Full, combinators::BoxBody};
use rong::{HostError, JSResult, RongJSError};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::io::Error as IoError;
use url::Url;

type HmacSha256 = Hmac<Sha256>;

/// A signed request, ready for `rong_rt::http`.
pub(crate) type SignedRequest = HttpRequest<BoxBody<Bytes, IoError>>;

const SERVICE: &str = "s3";
const TERMINATOR: &str = "aws4_request";
const ALGORITHM: &str = "AWS4-HMAC-SHA256";
const UNSIGNED_PAYLOAD: &str = "UNSIGNED-PAYLOAD";

pub(crate) fn s3_error(msg: impl Into<String>) -> RongJSError {
    HostError::new("ERR_S3", msg).with_name("S3Error").into()
}

pub(crate) fn missing_credentials_error(msg: impl Into<String>) -> RongJSError {
    HostError::new("ERR_S3_MISSING_CREDENTIALS", msg)
        .with_name("S3Error")
        .into()
}

/// RFC 3986 percent-encoding required by AWS Signature Version 4.
pub(crate) fn aws_uri_encode(input: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for &byte in input.as_bytes() {
        let is_unreserved = byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'.' | b'~')
            || (!encode_slash && byte == b'/');
        if is_unreserved {
            out.push(byte as char);
        } else {
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// SigV4 canonical header value: trimmed, with each run of spaces collapsed to one.
fn canonical_header_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for word in value.split_ascii_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    hex_lower(&digest)
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts arbitrary key lengths");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

fn derive_signing_key(secret_access_key: &str, date_stamp: &str, region: &str) -> [u8; 32] {
    let mut k_secret = Vec::with_capacity(4 + secret_access_key.len());
    k_secret.extend_from_slice(b"AWS4");
    k_secret.extend_from_slice(secret_access_key.as_bytes());

    let k_date = hmac_sha256(&k_secret, date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, SERVICE.as_bytes());
    hmac_sha256(&k_service, TERMINATOR.as_bytes())
}

#[derive(Debug)]
pub(crate) struct S3Target {
    pub uri: Uri,
    pub host_header: String,
    pub canonical_uri: String,
    pub canonical_query: String,
    pub region: String,
}

fn validate_virtual_host_bucket(bucket: &str) -> JSResult<()> {
    if bucket.is_empty()
        || bucket.len() > 63
        || !bucket
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        || bucket.starts_with('-')
        || bucket.ends_with('-')
        || bucket.starts_with('.')
        || bucket.ends_with('.')
        || bucket.contains("..")
    {
        return Err(s3_error(format!(
            "Bucket name '{}' is invalid for virtual-hosted-style addressing",
            bucket
        )));
    }
    Ok(())
}

pub(crate) fn build_canonical_query(params: &[(&str, &str)]) -> String {
    if params.is_empty() {
        return String::new();
    }
    let mut encoded: Vec<(String, String)> = params
        .iter()
        .map(|(k, v)| (aws_uri_encode(k, true), aws_uri_encode(v, true)))
        .collect();
    encoded.sort();
    let mut query = String::new();
    for (idx, (k, v)) in encoded.into_iter().enumerate() {
        if idx > 0 {
            query.push('&');
        }
        query.push_str(&k);
        query.push('=');
        query.push_str(&v);
    }
    query
}

pub(crate) fn resolve_target(
    config: &S3Config,
    object_key: Option<&str>,
    query_params: &[(&str, &str)],
) -> JSResult<S3Target> {
    config.validate_credentials()?;
    // An empty key addresses the bucket itself: PUT would be CreateBucket, DELETE
    // DeleteBucket and GET a listing.
    if let Some(key) = object_key
        && key.strip_prefix('/').unwrap_or(key).is_empty()
    {
        return Err(
            HostError::new("E_INVALID_ARG", "S3 object key must not be empty")
                .with_name("TypeError")
                .into(),
        );
    }

    let region = config.effective_region();
    let mut base_url = match config
        .endpoint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            let parsed = Url::parse(raw)
                .map_err(|e| s3_error(format!("Invalid S3 endpoint '{}': {}", raw, e)))?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err(s3_error(format!(
                    "Unsupported S3 endpoint scheme '{}': expected http or https",
                    parsed.scheme()
                )));
            }
            if !parsed.username().is_empty() || parsed.password().is_some() {
                return Err(s3_error("S3 endpoint must not embed credentials"));
            }
            if parsed.query().is_some() || parsed.fragment().is_some() {
                return Err(s3_error("S3 endpoint must not contain query or fragment"));
            }
            parsed
        }
        None => {
            let default_ep = format!("https://s3.{region}.amazonaws.com");
            Url::parse(&default_ep)
                .map_err(|e| s3_error(format!("Invalid S3 region '{}': {}", region, e)))?
        }
    };

    if config.virtual_hosted_style {
        validate_virtual_host_bucket(&config.bucket)?;
        let existing_host = base_url
            .host_str()
            .ok_or_else(|| s3_error("S3 endpoint is missing a host"))?
            .to_owned();
        if matches!(
            base_url.host(),
            Some(url::Host::Ipv4(_)) | Some(url::Host::Ipv6(_))
        ) {
            return Err(s3_error(
                "Virtual-hosted-style addressing requires a domain host rather than an IP address",
            ));
        }
        let vhost = format!("{}.{}", config.bucket, existing_host);
        base_url
            .set_host(Some(&vhost))
            .map_err(|e| s3_error(format!("Invalid virtual-hosted S3 host '{}': {}", vhost, e)))?;
    }

    let host_str = base_url
        .host_str()
        .ok_or_else(|| s3_error("S3 endpoint is missing a host"))?;
    let host_header = match base_url.port() {
        Some(port) => format!("{host_str}:{port}"),
        None => host_str.to_owned(),
    };

    let base_path = base_url.path().trim_end_matches('/');
    let canonical_uri = if config.virtual_hosted_style {
        match object_key {
            Some(key) => {
                let clean = key.strip_prefix('/').unwrap_or(key);
                let enc_key = aws_uri_encode(clean, false);
                format!("{base_path}/{enc_key}")
            }
            None => {
                if base_path.is_empty() {
                    "/".to_owned()
                } else {
                    base_path.to_owned()
                }
            }
        }
    } else {
        let enc_bucket = aws_uri_encode(&config.bucket, true);
        match object_key {
            Some(key) => {
                let clean = key.strip_prefix('/').unwrap_or(key);
                let enc_key = aws_uri_encode(clean, false);
                format!("{base_path}/{enc_bucket}/{enc_key}")
            }
            None => format!("{base_path}/{enc_bucket}"),
        }
    };

    let canonical_query = build_canonical_query(query_params);
    let raw_uri = if canonical_query.is_empty() {
        format!("{}://{}{}", base_url.scheme(), host_header, canonical_uri)
    } else {
        format!(
            "{}://{}{}?{}",
            base_url.scheme(),
            host_header,
            canonical_uri,
            canonical_query
        )
    };
    let uri = raw_uri
        .parse::<Uri>()
        .map_err(|e| s3_error(format!("Invalid S3 request URI '{}': {}", raw_uri, e)))?;

    Ok(S3Target {
        uri,
        host_header,
        canonical_uri,
        canonical_query,
        region: region.to_owned(),
    })
}

pub(crate) fn build_signed_request(
    method: Method,
    config: &S3Config,
    object_key: Option<&str>,
    query_params: &[(&str, &str)],
    extra_headers: &[(&str, &str)],
    payload: Bytes,
    now: DateTime<Utc>,
) -> JSResult<SignedRequest> {
    let target = resolve_target(config, object_key, query_params)?;
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    let payload_hash = sha256_hex(&payload);

    let mut signed_pairs: Vec<(String, String)> = Vec::with_capacity(4 + extra_headers.len());
    signed_pairs.push(("host".to_owned(), target.host_header.clone()));
    signed_pairs.push(("x-amz-content-sha256".to_owned(), payload_hash.clone()));
    signed_pairs.push(("x-amz-date".to_owned(), amz_date.clone()));

    if let Some(token) = config
        .session_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        signed_pairs.push(("x-amz-security-token".to_owned(), token.to_owned()));
    }

    for &(name, value) in extra_headers {
        signed_pairs.push((name.to_ascii_lowercase(), canonical_header_value(value)));
    }

    signed_pairs.sort_by(|a, b| a.0.cmp(&b.0));

    let mut canonical_headers = String::new();
    let mut signed_header_names = String::new();
    for (idx, (name, value)) in signed_pairs.iter().enumerate() {
        canonical_headers.push_str(name);
        canonical_headers.push(':');
        canonical_headers.push_str(value);
        canonical_headers.push('\n');

        if idx > 0 {
            signed_header_names.push(';');
        }
        signed_header_names.push_str(name);
    }

    let canonical_request = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        method.as_str(),
        target.canonical_uri,
        target.canonical_query,
        canonical_headers,
        signed_header_names,
        payload_hash
    );

    let credential_scope = format!("{date_stamp}/{}/{SERVICE}/{TERMINATOR}", target.region);
    let string_to_sign = format!(
        "{ALGORITHM}\n{amz_date}\n{credential_scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );

    let signing_key = derive_signing_key(&config.secret_access_key, &date_stamp, &target.region);
    let signature = hex_lower(&hmac_sha256(&signing_key, string_to_sign.as_bytes()));
    let authorization = format!(
        "{ALGORITHM} Credential={}/{credential_scope}, SignedHeaders={signed_header_names}, Signature={signature}",
        config.access_key_id
    );

    let is_put = method == Method::PUT;
    let mut builder = HttpRequest::builder().method(method).uri(target.uri);
    {
        let headers = builder
            .headers_mut()
            .ok_or_else(|| s3_error("Failed to initialize HTTP request headers"))?;
        for (name, value) in &signed_pairs {
            // Send exactly the values that were signed, Host included.
            let header_name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|e| s3_error(format!("Invalid S3 header name '{}': {}", name, e)))?;
            let header_value = HeaderValue::from_str(value)
                .map_err(|e| s3_error(format!("Invalid S3 header '{}' value: {}", name, e)))?;
            headers.insert(header_name, header_value);
        }
        let auth_val = HeaderValue::from_str(&authorization)
            .map_err(|e| s3_error(format!("Invalid Authorization header: {}", e)))?;
        headers.insert(header::AUTHORIZATION, auth_val);

        // hyper sends no Content-Length for an empty body, and S3 rejects a PUT without one
        // (411 MissingContentLength). The header is not signed, as SigV4 allows.
        if is_put {
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from(payload.len()));
        }

        let ua = rong_rt::get_user_agent();
        if let Ok(ua_val) = HeaderValue::from_str(&ua) {
            headers.insert(header::USER_AGENT, ua_val);
        }
    }

    builder
        .body(
            Full::new(payload)
                .map_err(|_| IoError::other("infallible body error"))
                .boxed(),
        )
        .map_err(|e| s3_error(format!("Failed to build S3 request: {}", e)))
}

pub(crate) fn presign_object_url(
    method: &str,
    config: &S3Config,
    object_key: &str,
    expires_in: u32,
    now: DateTime<Utc>,
) -> JSResult<String> {
    let http_method = match method.to_ascii_uppercase().as_str() {
        "GET" => "GET",
        "PUT" => "PUT",
        "DELETE" => "DELETE",
        other => {
            return Err(HostError::new(
                "ERR_S3_INVALID_METHOD",
                format!("Unsupported presign method: {}", other),
            )
            .with_name("S3Error")
            .into());
        }
    };

    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    let region = config.effective_region();
    let credential_scope = format!("{date_stamp}/{region}/{SERVICE}/{TERMINATOR}");
    let credential = format!("{}/{credential_scope}", config.access_key_id);
    let expires_str = expires_in.to_string();

    let mut query_params: Vec<(&str, &str)> = vec![
        ("X-Amz-Algorithm", ALGORITHM),
        ("X-Amz-Credential", &credential),
        ("X-Amz-Date", &amz_date),
        ("X-Amz-Expires", &expires_str),
        ("X-Amz-SignedHeaders", "host"),
    ];
    if let Some(token) = config
        .session_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        query_params.push(("X-Amz-Security-Token", token));
    }

    let target = resolve_target(config, Some(object_key), &query_params)?;
    let canonical_headers = format!("host:{}\n", target.host_header);
    let canonical_request = format!(
        "{}\n{}\n{}\n{}\nhost\n{UNSIGNED_PAYLOAD}",
        http_method, target.canonical_uri, target.canonical_query, canonical_headers
    );

    let string_to_sign = format!(
        "{ALGORITHM}\n{amz_date}\n{credential_scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );
    let signing_key = derive_signing_key(&config.secret_access_key, &date_stamp, &target.region);
    let signature = hex_lower(&hmac_sha256(&signing_key, string_to_sign.as_bytes()));

    Ok(format!("{}&X-Amz-Signature={signature}", target.uri))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn aws_reference_sigv4_presign_vector_matches_spec() {
        // Official AWS S3 SigV4 presigned URL test vector:
        // https://docs.aws.amazon.com/AmazonS3/latest/API/sigv4-query-string-auth.html
        let cfg = S3Config {
            access_key_id: "AKIAIOSFODNN7EXAMPLE".to_owned(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_owned(),
            session_token: None,
            region: "us-east-1".to_owned(),
            endpoint: Some("https://s3.amazonaws.com".to_owned()),
            bucket: "examplebucket".to_owned(),
            acl: None,
            virtual_hosted_style: true,
        };
        let fixed_time = Utc.with_ymd_and_hms(2013, 5, 24, 0, 0, 0).unwrap();
        let url = presign_object_url("GET", &cfg, "test.txt", 86400, fixed_time).unwrap();
        assert_eq!(
            url,
            "https://examplebucket.s3.amazonaws.com/test.txt?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20130524T000000Z&X-Amz-Expires=86400&X-Amz-SignedHeaders=host&X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
        );
    }

    fn local_config() -> S3Config {
        S3Config {
            access_key_id: "AKIAIOSFODNN7EXAMPLE".to_owned(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_owned(),
            session_token: None,
            region: "us-east-1".to_owned(),
            endpoint: Some("http://127.0.0.1:9000".to_owned()),
            bucket: "bucket".to_owned(),
            acl: None,
            virtual_hosted_style: false,
        }
    }

    #[test]
    fn header_values_are_trimmed_and_space_runs_collapsed() {
        assert_eq!(
            canonical_header_value("  text/plain;   charset=utf-8 "),
            "text/plain; charset=utf-8"
        );
        assert_eq!(canonical_header_value("a\tb"), "a b");
        assert_eq!(canonical_header_value(""), "");
    }

    #[test]
    fn empty_put_sends_content_length_zero() {
        let req = build_signed_request(
            Method::PUT,
            &local_config(),
            Some("empty.txt"),
            &[],
            &[("content-type", "text/plain")],
            Bytes::new(),
            Utc::now(),
        )
        .unwrap();
        assert_eq!(req.headers().get(header::CONTENT_LENGTH).unwrap(), "0");
    }

    #[test]
    fn empty_object_key_is_rejected() {
        for key in ["", "/"] {
            assert!(
                build_signed_request(
                    Method::DELETE,
                    &local_config(),
                    Some(key),
                    &[],
                    &[],
                    Bytes::new(),
                    Utc::now(),
                )
                .is_err(),
                "{key:?}"
            );
            assert!(presign_object_url("GET", &local_config(), key, 60, Utc::now()).is_err());
        }
    }

    #[test]
    fn object_keys_are_encoded_like_aws() {
        let target = resolve_target(
            &local_config(),
            Some("dir/a b+c%d=e&f~g#h?i(1)!'\u{4e2d}.txt"),
            &[],
        )
        .unwrap();
        assert_eq!(
            target.canonical_uri,
            "/bucket/dir/a%20b%2Bc%25d%3De%26f~g%23h%3Fi%281%29%21%27%E4%B8%AD.txt"
        );
        // The path sent is the path signed: `http::Uri` must not re-encode or normalise it.
        assert_eq!(target.uri.path(), target.canonical_uri);
    }

    #[test]
    fn aws_reference_sigv4_header_authorization_matches_spec() {
        // Official AWS S3 SigV4 GET Object header authorization test vector:
        // https://docs.aws.amazon.com/AmazonS3/latest/API/sig-v4-header-based-auth.html
        let cfg = S3Config {
            access_key_id: "AKIAIOSFODNN7EXAMPLE".to_owned(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_owned(),
            session_token: None,
            region: "us-east-1".to_owned(),
            endpoint: Some("https://s3.amazonaws.com".to_owned()),
            bucket: "examplebucket".to_owned(),
            acl: None,
            virtual_hosted_style: true,
        };
        let fixed_time = Utc.with_ymd_and_hms(2013, 5, 24, 0, 0, 0).unwrap();
        let req = build_signed_request(
            Method::GET,
            &cfg,
            Some("test.txt"),
            &[],
            &[("range", "bytes=0-9")],
            Bytes::new(),
            fixed_time,
        )
        .unwrap();
        let auth = req
            .headers()
            .get(header::AUTHORIZATION)
            .unwrap()
            .to_str()
            .unwrap();
        assert_eq!(
            auth,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }
}
