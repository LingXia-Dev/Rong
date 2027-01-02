use crate::config::{EndpointOwner, S3Config};
use crate::namespace::S3Namespace;
use crate::sigv4::{SignedRequest, build_signed_request, presign_object_url, s3_error};
use crate::types::{S3ListEntry, S3ListResult};
use crate::xml::{parse_list_bucket_result, parse_s3_error};
use bytes::Bytes;
use chrono::Utc;
use http::{HeaderMap, Method, StatusCode, header};
use rong::{HostError, JSResult, RongJSError};
use rong_rt::http::{BytesResponse, HttpErrorKind, RequestOptions, send_bytes};
use std::collections::HashSet;
use std::time::Duration;

/// Attempts per request, counting the first. rust-s3 retried once; S3 asks clients to retry
/// 500/503 (`InternalError`, `SlowDown`) with backoff, so allow two retries.
const MAX_ATTEMPTS: u32 = 3;
const RETRY_BASE_DELAY: Duration = Duration::from_millis(200);

fn is_retryable_status(status: StatusCode) -> bool {
    matches!(status.as_u16(), 500 | 502 | 503 | 504)
}

/// The options of one request, once this thread's guard allows its host.
fn guarded_options(owner: EndpointOwner, request: &SignedRequest) -> JSResult<RequestOptions> {
    let options = RequestOptions::new();
    if owner == EndpointOwner::Host {
        return Ok(options);
    }
    let host = request.uri().host().unwrap_or_default();
    let allowed = rong::network::check_access(host);
    #[cfg(feature = "network-observer")]
    if let Err(error) = &allowed {
        rong_rt::http::notify_network_blocked(request, &error.to_string());
    }
    allowed?;
    Ok(match rong::network::runtime_guard() {
        Some(guard) => options.with_network_access_guard(guard),
        None => options,
    })
}

/// Sign and send a request, retrying transport failures and transient 5xx responses.
///
/// Every operation here (PUT of a whole object, GET, HEAD, DELETE, LIST) is idempotent, so a
/// retry cannot apply a change twice. `build` signs afresh for each attempt, so a retry
/// carries a current `x-amz-date`.
async fn send_signed<F>(
    owner: EndpointOwner,
    op: &str,
    target: &str,
    mut build: F,
) -> JSResult<BytesResponse>
where
    F: FnMut() -> JSResult<SignedRequest>,
{
    let mut attempt = 1;
    loop {
        let request = build()?;
        let options = guarded_options(owner, &request)?;
        let result = send_bytes(request, options).await;
        let retry = match &result {
            Ok(response) => is_retryable_status(response.status),
            Err(e) => e.kind() == HttpErrorKind::Transport,
        };
        if !retry || attempt >= MAX_ATTEMPTS {
            return result.map_err(|e| match e.kind() {
                HttpErrorKind::AccessDenied => {
                    HostError::new(rong::error::E_PERMISSION_DENIED, e.message()).into()
                }
                _ => s3_error(format!("{op} {target}: {e}")),
            });
        }
        tokio::time::sleep(RETRY_BASE_DELAY * 2u32.pow(attempt - 1)).await;
        attempt += 1;
    }
}

#[derive(Debug)]
pub(crate) struct HeadMetadata {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub content_length: u64,
    pub content_type: Option<String>,
}

fn header_string(headers: &HeaderMap, name: header::HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

fn format_http_failure(op: &str, target: &str, status: StatusCode, body: &[u8]) -> RongJSError {
    if let Ok(text) = std::str::from_utf8(body) {
        if let Some((code, msg)) = parse_s3_error(text) {
            if msg.is_empty() {
                return s3_error(format!("{op} {target}: HTTP {} ({code})", status.as_u16()));
            }
            return s3_error(format!(
                "{op} {target}: HTTP {} ({code}: {msg})",
                status.as_u16()
            ));
        }
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            let preview: String = trimmed.chars().take(240).collect();
            return s3_error(format!(
                "{op} {target}: HTTP {} ({preview})",
                status.as_u16()
            ));
        }
    }
    s3_error(format!("{op} {target}: HTTP {}", status.as_u16()))
}

pub(crate) async fn put_object(
    config: &S3Config,
    owner: EndpointOwner,
    key: &str,
    body: Bytes,
    content_type: &str,
) -> JSResult<()> {
    let mut extra_headers: Vec<(&str, &str)> = vec![("content-type", content_type)];
    if let Some(acl) = config
        .acl
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        extra_headers.push(("x-amz-acl", acl));
    }

    let response = send_signed(owner, "PUT", key, || {
        build_signed_request(
            Method::PUT,
            config,
            Some(key),
            &[],
            &extra_headers,
            body.clone(),
            Utc::now(),
        )
    })
    .await?;

    if !response.status.is_success() {
        return Err(format_http_failure(
            "PUT",
            key,
            response.status,
            &response.body,
        ));
    }
    Ok(())
}

pub(crate) async fn get_object(
    config: &S3Config,
    owner: EndpointOwner,
    key: &str,
    range: Option<(u64, Option<u64>)>,
) -> JSResult<Bytes> {
    if let Some((start, Some(end))) = range
        && start >= end
    {
        // Verify credentials and object existence without transferring body bytes.
        let head = head_object(config, owner, key).await?;
        if head.is_none() {
            return Err(s3_error(format!("GET {key}: HTTP 404 (NoSuchKey)")));
        }
        return Ok(Bytes::new());
    }

    let range_header = range.map(|(start, end_opt)| match end_opt {
        Some(end) => format!("bytes={start}-{}", end - 1),
        None => format!("bytes={start}-"),
    });
    let mut extra_headers: Vec<(&str, &str)> = Vec::new();
    if let Some(ref rh) = range_header {
        extra_headers.push(("range", rh.as_str()));
    }

    let response = send_signed(owner, "GET", key, || {
        build_signed_request(
            Method::GET,
            config,
            Some(key),
            &[],
            &extra_headers,
            Bytes::new(),
            Utc::now(),
        )
    })
    .await?;

    if response.status == StatusCode::PARTIAL_CONTENT {
        return Ok(response.body);
    }
    if response.status == StatusCode::RANGE_NOT_SATISFIABLE && range.is_some() {
        return Ok(Bytes::new());
    }
    if response.status.is_success() {
        if let Some((start, end_opt)) = range {
            // Fallback slice in case a non-compliant mock server returns 200 OK for a Range GET.
            let len = response.body.len();
            let s = (start as usize).min(len);
            let e = end_opt.map_or(len, |v| (v as usize).min(len));
            if s >= e {
                return Ok(Bytes::new());
            }
            return Ok(response.body.slice(s..e));
        }
        return Ok(response.body);
    }

    Err(format_http_failure(
        "GET",
        key,
        response.status,
        &response.body,
    ))
}

pub(crate) async fn delete_object(
    config: &S3Config,
    owner: EndpointOwner,
    key: &str,
) -> JSResult<()> {
    let response = send_signed(owner, "DELETE", key, || {
        build_signed_request(
            Method::DELETE,
            config,
            Some(key),
            &[],
            &[],
            Bytes::new(),
            Utc::now(),
        )
    })
    .await?;

    if !response.status.is_success() {
        return Err(format_http_failure(
            "DELETE",
            key,
            response.status,
            &response.body,
        ));
    }
    Ok(())
}

pub(crate) async fn head_object(
    config: &S3Config,
    owner: EndpointOwner,
    key: &str,
) -> JSResult<Option<HeadMetadata>> {
    let response = send_signed(owner, "HEAD", key, || {
        build_signed_request(
            Method::HEAD,
            config,
            Some(key),
            &[],
            &[],
            Bytes::new(),
            Utc::now(),
        )
    })
    .await?;

    if response.status == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !response.status.is_success() {
        return Err(format_http_failure(
            "HEAD",
            key,
            response.status,
            &response.body,
        ));
    }

    let content_length = header_string(&response.headers, header::CONTENT_LENGTH)
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(0);

    Ok(Some(HeadMetadata {
        etag: header_string(&response.headers, header::ETAG),
        last_modified: header_string(&response.headers, header::LAST_MODIFIED),
        content_length,
        content_type: header_string(&response.headers, header::CONTENT_TYPE),
    }))
}

pub(crate) fn presign(
    config: &S3Config,
    key: &str,
    method: &str,
    expires_in: u32,
) -> JSResult<String> {
    presign_object_url(method, config, key, expires_in, Utc::now())
}

const MAX_EMPTY_TRUNCATED_PAGES: u32 = 16;

pub(crate) async fn list_objects(
    config: &S3Config,
    owner: EndpointOwner,
    namespace: Option<&str>,
    prefix: &str,
    start_after: Option<&str>,
    max_keys: Option<usize>,
) -> JSResult<S3ListResult> {
    let mut contents = Vec::new();
    let mut continuation_token: Option<String> = None;
    let mut is_truncated = false;
    // A server that hands back a token it already gave, or keeps returning empty truncated
    // pages, would otherwise keep this loop (and its memory) growing forever.
    let mut seen_tokens: HashSet<String> = HashSet::new();
    let mut empty_truncated_pages = 0u32;

    loop {
        let page_max = match max_keys {
            Some(0) => 1usize,
            Some(max) => (max.saturating_sub(contents.len())).clamp(1, 1000),
            None => 1000usize,
        };
        let page_max_str = page_max.to_string();

        let mut query: Vec<(&str, &str)> = vec![("list-type", "2"), ("max-keys", &page_max_str)];
        if !prefix.is_empty() {
            query.push(("prefix", prefix));
        }
        if continuation_token.is_none()
            && let Some(after) = start_after
            && !after.is_empty()
        {
            query.push(("start-after", after));
        }
        if let Some(ref token) = continuation_token {
            query.push(("continuation-token", token.as_str()));
        }

        let response = send_signed(owner, "LIST", &config.bucket, || {
            build_signed_request(
                Method::GET,
                config,
                None,
                &query,
                &[],
                Bytes::new(),
                Utc::now(),
            )
        })
        .await?;

        if !response.status.is_success() {
            return Err(format_http_failure(
                "LIST",
                &config.bucket,
                response.status,
                &response.body,
            ));
        }

        let xml_text = std::str::from_utf8(&response.body)
            .map_err(|e| s3_error(format!("LIST: invalid UTF-8 XML response: {e}")))?;
        let page = parse_list_bucket_result(xml_text)
            .map_err(|e| s3_error(format!("LIST: failed to parse XML response: {e}")))?;

        let page_was_empty = page.contents.is_empty();
        for obj in page.contents {
            if let Some(after) = start_after
                && obj.key.as_str() <= after
            {
                continue;
            }

            // Always validate namespace isolation before deciding truncation so an out-of-namespace
            // key on a zero-maxKeys probe is still caught.
            let stripped_key = S3Namespace::strip(namespace, &obj.key)?;

            if let Some(max) = max_keys
                && contents.len() >= max
            {
                is_truncated = true;
                return Ok(S3ListResult {
                    contents,
                    is_truncated,
                });
            }

            contents.push(S3ListEntry {
                key: stripped_key,
                size: obj.size as f64,
                last_modified: obj.last_modified,
                etag: obj.etag,
            });
        }

        if let Some(max) = max_keys
            && contents.len() >= max
        {
            is_truncated = page.is_truncated;
            break;
        }

        if !page.is_truncated {
            break;
        }
        if page_was_empty {
            empty_truncated_pages += 1;
            if empty_truncated_pages >= MAX_EMPTY_TRUNCATED_PAGES {
                return Err(s3_error(format!(
                    "LIST: S3 returned {MAX_EMPTY_TRUNCATED_PAGES} empty truncated pages in a row"
                )));
            }
        } else {
            empty_truncated_pages = 0;
        }

        let Some(next_tok) = page.next_continuation_token else {
            return Err(s3_error(
                "LIST: S3 returned IsTruncated=true without NextContinuationToken",
            ));
        };
        if !seen_tokens.insert(next_tok.clone()) {
            return Err(s3_error(
                "LIST: S3 repeated a NextContinuationToken; refusing to loop",
            ));
        }
        continuation_token = Some(next_tok);
    }

    Ok(S3ListResult {
        contents,
        is_truncated,
    })
}
