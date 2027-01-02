//! `fetch` and `Rong.SSE` hand the host's runtime guard every address a name resolves to.
use rong_http::{NetworkAccessGuard, set_network_access_guard_scoped};
use rong_rt::http::{HttpError, Uri};
use rong_test::http::axum::{Router, http::header, response::Redirect, routing::get};
use rong_test::http::spawn_axum;
use rong_test::*;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Allows every domain; the runtime guard refuses the path `/refused` and, if asked, the
/// addresses of `localhost`. The same server stays reachable as `127.0.0.1`.
struct Policy {
    refuses_name: bool,
}

struct AddressPolicy {
    refuses_name: bool,
}

impl NetworkAccessGuard for Policy {
    fn check_access(&self, _domain: &str) -> JSResult<()> {
        Ok(())
    }

    fn runtime_guard(&self) -> Option<Arc<dyn rong_rt::http::NetworkAccessGuard>> {
        Some(Arc::new(AddressPolicy {
            refuses_name: self.refuses_name,
        }))
    }
}

impl rong_rt::http::NetworkAccessGuard for AddressPolicy {
    fn check_access(&self, uri: &Uri) -> Result<(), HttpError> {
        if uri.path() == "/refused" {
            return Err(HttpError::access_denied("path refused"));
        }
        Ok(())
    }

    fn check_resolved_address(&self, host: &str, address: IpAddr) -> Result<(), HttpError> {
        if self.refuses_name && host == "localhost" && address.is_loopback() {
            return Err(HttpError::access_denied(format!("{host} is local")));
        }
        Ok(())
    }
}

/// Domains only, as a guard written before `runtime_guard`.
struct DomainsOnly;

impl NetworkAccessGuard for DomainsOnly {
    fn check_access(&self, _domain: &str) -> JSResult<()> {
        Ok(())
    }
}

/// What `expression` gives under `guard`; it may use `named` and `literal`, the same server by
/// name and by address, and the two helpers.
fn outcome(guard: impl NetworkAccessGuard + Send + 'static, expression: &str) -> String {
    let script = format!(
        r#"(async () => {{
            const failed = e => [e.name, e.code, e.reason ?? "-", e.message].join(" | ");
            const load = url => fetch(url).then(r => r.text(), failed);
            const listen = async url => {{
                try {{
                    for await (const event of new Rong.SSE(url)) return event.data;
                }} catch (e) {{
                    return failed(e);
                }}
            }};
            return await {expression};
        }})()"#
    );
    let result = Arc::new(Mutex::new(String::new()));
    let out = result.clone();
    async_run!(move |ctx: JSContext| async move {
        rong_event::init(&ctx)?;
        rong_exception::init(&ctx)?;
        rong_abort::init(&ctx)?;
        rong_url::init(&ctx)?;
        rong_buffer::init(&ctx)?;
        rong_encoding::init(&ctx)?;
        rong_stream::init(&ctx)?;
        rong_http::init(&ctx)?;

        let port = Arc::new(Mutex::new(0u16));
        let named_port = port.clone();
        let app = Router::new()
            .route("/hello", get(|| async { "hello" }))
            .route("/refused", get(|| async { "reached" }))
            .route(
                "/to-name",
                get(move || async move {
                    let port = *named_port.lock().unwrap();
                    Redirect::temporary(&format!("http://localhost:{port}/hello"))
                }),
            )
            .route(
                "/events",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "text/event-stream")],
                        "data: hi\n\n",
                    )
                }),
            );
        let addr = spawn_axum(app).await.expect("test server");
        *port.lock().unwrap() = addr.port();
        ctx.global()
            .set("named", format!("http://localhost:{}", addr.port()))?;
        ctx.global()
            .set("literal", format!("http://127.0.0.1:{}", addr.port()))?;

        let _guard = set_network_access_guard_scoped(Box::new(guard));
        let text: String = tokio::time::timeout(
            Duration::from_secs(20),
            ctx.eval_async(Source::from_bytes(script)),
        )
        .await
        .expect("the script must end")?;
        *out.lock().unwrap() = text;
        Ok(())
    });
    result.lock().unwrap().clone()
}

const REFUSING: Policy = Policy { refuses_name: true };
const ALLOWING: Policy = Policy {
    refuses_name: false,
};
const FETCH_REFUSED: &str = "Error | E_PERMISSION_DENIED | - | localhost is local";

#[test]
fn fetch_refuses_a_name_by_its_address() {
    assert_eq!(outcome(REFUSING, "load(`${named}/hello`)"), FETCH_REFUSED);
    assert_eq!(outcome(REFUSING, "load(`${literal}/hello`)"), "hello");
    assert_eq!(outcome(ALLOWING, "load(`${named}/hello`)"), "hello");
}

#[test]
fn fetch_judges_the_address_a_redirect_leads_to() {
    assert_eq!(
        outcome(REFUSING, "load(`${literal}/to-name`)"),
        FETCH_REFUSED
    );
    assert_eq!(outcome(ALLOWING, "load(`${literal}/to-name`)"), "hello");
}

#[test]
fn sse_refuses_a_name_by_its_address() {
    assert_eq!(
        outcome(REFUSING, "listen(`${named}/events`)"),
        "Error | E_PERMISSION_DENIED | access_denied | sse request failed: localhost is local"
    );
    assert_eq!(outcome(REFUSING, "listen(`${literal}/events`)"), "hi");
    assert_eq!(outcome(ALLOWING, "listen(`${named}/events`)"), "hi");
}

#[test]
fn the_runtime_guard_judges_urls_too() {
    assert_eq!(
        outcome(ALLOWING, "load(`${literal}/refused`)"),
        "Error | E_PERMISSION_DENIED | - | path refused"
    );
    assert_eq!(
        outcome(ALLOWING, "listen(`${literal}/refused`)"),
        "Error | E_PERMISSION_DENIED | access_denied | sse request failed: path refused"
    );
}

#[test]
fn a_guard_without_one_allows_every_address() {
    assert_eq!(outcome(DomainsOnly, "load(`${named}/hello`)"), "hello");
    assert_eq!(outcome(DomainsOnly, "listen(`${named}/events`)"), "hi");
}

/// The standard `TypeError` stays for everything the guard did not refuse.
#[test]
fn a_failed_connection_is_not_a_refusal() {
    assert_eq!(
        outcome(ALLOWING, "load('http://127.0.0.1:1/')"),
        "TypeError | E_IO | - | fetch failed"
    );
}
