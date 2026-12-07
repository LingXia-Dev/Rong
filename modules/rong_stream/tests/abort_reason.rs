//! pipeTo rejects with its signal's abort reason, also when the pipe is the
//! only thing still using the signal.
use rong_test::*;
use std::time::Duration;

fn setup(ctx: &JSContext) -> JSResult<()> {
    rong_event::init(ctx)?;
    rong_exception::init(ctx)?;
    rong_abort::init(ctx)?;
    rong_stream::init(ctx)
}

/// Runs `signal_expr` as the pipe's signal over a source that never produces,
/// and returns the name of what pipeTo rejected with.
fn rejection_name(prelude: &'static str, signal_expr: &'static str) -> String {
    let name = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let out = name.clone();
    async_run!(move |ctx: JSContext| async move {
        setup(&ctx)?;
        let script = format!(
            r#"(async () => {{
                let controller;
                const source = new ReadableStream({{ start(c) {{ controller = c; }} }});
                const sink = new WritableStream({{ write() {{}} }});
                {prelude}
                try {{
                    await source.pipeTo(sink, {{ signal: {signal_expr} }});
                    return "resolved";
                }} catch (error) {{
                    return String(error && error.name);
                }} finally {{
                    controller.close();
                }}
            }})()"#
        );
        let settled: String = tokio::time::timeout(
            Duration::from_secs(5),
            ctx.eval_async(Source::from_bytes(script)),
        )
        .await
        .expect("pipeTo must settle once its signal aborts")?;
        *out.lock().unwrap() = settled;
        Ok(())
    });
    let name = name.lock().unwrap().clone();
    name
}

/// Control: the script keeps the signal.
#[test]
fn a_signal_the_script_keeps() {
    assert_eq!(
        rejection_name(
            "const signal = AbortSignal.timeout(20); globalThis.keep = signal;",
            "signal"
        ),
        "TimeoutError"
    );
}

#[test]
fn a_signal_only_the_pipe_uses() {
    assert_eq!(
        rejection_name("", "AbortSignal.timeout(20)"),
        "TimeoutError"
    );
}
