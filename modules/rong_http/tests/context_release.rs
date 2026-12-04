//! A context whose module-scope code holds fetch objects is released once the
//! embedder drops it.
use rong_test::context_release::assert_released;
use rong_test::*;

fn setup(ctx: &JSContext) -> JSResult<()> {
    rong_event::init(ctx)?;
    rong_exception::init(ctx)?;
    rong_abort::init(ctx)?;
    rong_url::init(ctx)?;
    rong_buffer::init(ctx)?;
    rong_encoding::init(ctx)?;
    rong_stream::init(ctx)?;
    rong_http::init(ctx)
}

#[test]
fn headers_control() {
    assert_released(
        "Headers",
        setup,
        r#"globalThis.keep = new Headers({ a: "b" });"#,
    );
}

#[test]
fn bodyless_response_control() {
    assert_released(
        "Response(null)",
        setup,
        "globalThis.keep = new Response(null);",
    );
}

#[test]
fn response_with_body_held_at_module_scope() {
    assert_released(
        "Response with body",
        setup,
        r#"globalThis.keep = new Response("x".repeat(1 << 20));"#,
    );
}

#[test]
fn response_with_stream_body_held_at_module_scope() {
    assert_released(
        "Response with stream body",
        setup,
        r#"
        const stream = new ReadableStream({ pull(controller) { controller.enqueue(new Uint8Array(16)); } });
        globalThis.keep = new Response(stream);
        "#,
    );
}

#[test]
fn cloned_response_held_at_module_scope() {
    assert_released(
        "Response.clone",
        setup,
        r#"globalThis.keep = new Response("body").clone();"#,
    );
}

#[test]
fn request_with_body_held_at_module_scope() {
    assert_released(
        "Request with body",
        setup,
        r#"globalThis.keep = new Request("http://127.0.0.1/", { method: "POST", body: "x".repeat(1 << 20) });"#,
    );
}

#[test]
fn request_with_signal_held_at_module_scope() {
    assert_released(
        "Request with signal",
        setup,
        r#"globalThis.keep = new Request("http://127.0.0.1/", { signal: new AbortController().signal });"#,
    );
}

#[test]
fn consumed_response_body_held_at_module_scope() {
    assert_released(
        "Response after text()",
        setup,
        r#"
        const response = new Response("body");
        await response.text();
        globalThis.keep = response;
        "#,
    );
}
