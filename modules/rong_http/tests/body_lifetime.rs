//! A body stream taken from a Response carries the body, also when the
//! Response itself is gone by the time the stream is read.
use rong_test::*;
use std::time::Duration;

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

/// Reads the stream `stream_expr` yields to its end, as text.
fn read_text(prelude: &'static str, stream_expr: &'static str) -> String {
    let text = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let out = text.clone();
    async_run!(move |ctx: JSContext| async move {
        setup(&ctx)?;
        let script = format!(
            r#"(async () => {{
                {prelude}
                const reader = ({stream_expr}).getReader();
                const decoder = new TextDecoder();
                let text = "";
                for (;;) {{
                    const {{ value, done }} = await reader.read();
                    if (done) break;
                    text += decoder.decode(value, {{ stream: true }});
                }}
                return text;
            }})()"#
        );
        let read: String = tokio::time::timeout(
            Duration::from_secs(5),
            ctx.eval_async(Source::from_bytes(script)),
        )
        .await
        .expect("the body stream must end")?;
        *out.lock().unwrap() = read;
        Ok(())
    });
    let text = text.lock().unwrap().clone();
    text
}

/// Control: the script keeps the response.
#[test]
fn a_body_stream_of_a_response_the_script_keeps() {
    assert_eq!(
        read_text(
            r#"globalThis.keep = new Response("hello");"#,
            "globalThis.keep.body"
        ),
        "hello"
    );
}

#[test]
fn a_body_stream_of_a_response_nobody_keeps() {
    assert_eq!(read_text("", r#"new Response("hello").body"#), "hello");
}
