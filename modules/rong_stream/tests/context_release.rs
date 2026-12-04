//! A context whose module-scope code holds stream objects is released once the
//! embedder drops it.
use rong_test::context_release::assert_released;
use rong_test::*;

fn setup(ctx: &JSContext) -> JSResult<()> {
    rong_event::init(ctx)?;
    rong_exception::init(ctx)?;
    rong_abort::init(ctx)?;
    rong_encoding::init(ctx)?;
    rong_stream::init(ctx)
}

#[test]
fn readable_stream_control() {
    assert_released(
        "ReadableStream",
        setup,
        "globalThis.keep = new ReadableStream();",
    );
}

#[test]
fn writable_stream_with_sink_held_at_module_scope() {
    assert_released(
        "WritableStream with sink",
        setup,
        r#"
        const chunks = [];
        globalThis.keep = new WritableStream({ write(chunk) { chunks.push(chunk); } });
        "#,
    );
}

#[test]
fn writer_held_at_module_scope() {
    assert_released(
        "WritableStream writer",
        setup,
        r#"
        const stream = new WritableStream({ write() {} });
        globalThis.keep = stream.getWriter();
        "#,
    );
}

#[test]
fn compression_stream_held_at_module_scope() {
    assert_released(
        "CompressionStream",
        setup,
        r#"globalThis.keep = new CompressionStream("gzip");"#,
    );
}

#[test]
fn decompression_stream_held_at_module_scope() {
    assert_released(
        "DecompressionStream",
        setup,
        r#"globalThis.keep = new DecompressionStream("gzip");"#,
    );
}

#[test]
fn piped_stream_held_at_module_scope() {
    assert_released(
        "pipeThrough",
        setup,
        r#"
        const source = new ReadableStream({ pull(controller) { controller.enqueue(new Uint8Array(16)); } });
        globalThis.keep = source.pipeThrough(new CompressionStream("gzip"));
        "#,
    );
}
