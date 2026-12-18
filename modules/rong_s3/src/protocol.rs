use crate::config::S3Config;
use crate::namespace::S3Namespace;
use crate::sigv4::{build_signed_request, presign_object_url, s3_error};
use crate::types::{S3ListEntry, S3ListResult};
use crate::xml::{parse_list_bucket_result, parse_s3_error};
use bytes::Bytes;
use chrono::Utc;
use http::{HeaderMap, Method, StatusCode, header};
use rong::{JSResult, RongJSError};
use rong_rt::http::{RequestOptions, send_bytes};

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

    let request = build_signed_request(
        Method::PUT,
        config,
        Some(key),
        &[],
        &extra_headers,
        body,
        Utc::now(),
    )?;
    let response = send_bytes(request, RequestOptions::new())
        .await
        .map_err(|e| s3_error(format!("PUT {key}: {e}")))?;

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
    key: &str,
    range: Option<(u64, Option<u64>)>,
) -> JSResult<Bytes> {
    if let Some((start, Some(end))) = range
        && start >= end
    {
        // Verify credentials and object existence without transferring body bytes.
        let head = head_object(config, key).await?;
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

    let request = build_signed_request(
        Method::GET,
        config,
        Some(key),
        &[],
        &extra_headers,
        Bytes::new(),
        Utc::now(),
    )?;
    let response = send_bytes(request, RequestOptions::new())
        .await
        .map_err(|e| s3_error(format!("GET {key}: {e}")))?;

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

pub(crate) async fn delete_object(config: &S3Config, key: &str) -> JSResult<()> {
    let request = build_signed_request(
        Method::DELETE,
        config,
        Some(key),
        &[],
        &[],
        Bytes::new(),
        Utc::now(),
    )?;
    let response = send_bytes(request, RequestOptions::new())
        .await
        .map_err(|e| s3_error(format!("DELETE {key}: {e}")))?;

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

pub(crate) async fn head_object(config: &S3Config, key: &str) -> JSResult<Option<HeadMetadata>> {
    let request = build_signed_request(
        Method::HEAD,
        config,
        Some(key),
        &[],
        &[],
        Bytes::new(),
        Utc::now(),
    )?;
    let response = send_bytes(request, RequestOptions::new())
        .await
        .map_err(|e| s3_error(format!("HEAD {key}: {e}")))?;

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

pub(crate) async fn list_objects(
    config: &S3Config,
    namespace: Option<&str>,
    prefix: &str,
    start_after: Option<&str>,
    max_keys: Option<usize>,
) -> JSResult<S3ListResult> {
    let mut contents = Vec::new();
    let mut continuation_token: Option<String> = None;
    let mut is_truncated = false;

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

        let request = build_signed_request(
            Method::GET,
            config,
            None,
            &query,
            &[],
            Bytes::new(),
            Utc::now(),
        )?;
        let response = send_bytes(request, RequestOptions::new())
            .await
            .map_err(|e| s3_error(format!("LIST: {e}")))?;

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

        let Some(next_tok) = page.next_continuation_token else {
            return Err(s3_error(
                "LIST: S3 returned IsTruncated=true without NextContinuationToken",
            ));
        };
        continuation_token = Some(next_tok);
    }

    Ok(S3ListResult {
        contents,
        is_truncated,
    })
}
