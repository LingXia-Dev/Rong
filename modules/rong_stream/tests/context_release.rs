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

/// The source's functions reach the module's scope, and so the global.
const SOURCE: &str = r#"
    let controller;
    const make = () => new ReadableStream({
        start(c) { controller = c; },
        cancel() { controller = undefined; },
    });
"#;

#[test]
fn readable_stream_with_source_held_at_module_scope() {
    assert_released(
        "ReadableStream with source",
        setup,
        &format!("{SOURCE} globalThis.keep = make();"),
    );
}

#[test]
fn source_that_refers_to_its_stream() {
    assert_released(
        "ReadableStream in a cycle with its source",
        setup,
        r#"
        const source = { cancel() { return source.stream; } };
        source.stream = new ReadableStream(source);
        globalThis.keep = source;
        "#,
    );
}

#[test]
fn reader_with_a_read_in_flight_held_at_module_scope() {
    assert_released(
        "ReadableStream reader",
        setup,
        &format!("{SOURCE} globalThis.keep = make().getReader(); globalThis.read = keep.read();"),
    );
}

#[test]
fn tee_branches_held_at_module_scope() {
    assert_released(
        "tee",
        setup,
        &format!("{SOURCE} globalThis.keep = make().tee();"),
    );
}

#[test]
fn pipe_with_an_open_source_held_at_module_scope() {
    assert_released(
        "pipe in flight",
        setup,
        &format!(
            "{SOURCE} globalThis.keep = make();
             globalThis.piped = keep.pipeTo(new WritableStream({{ write() {{}} }}));"
        ),
    );
}

#[test]
fn stream_whose_cancel_never_settles() {
    assert_released(
        "pending cancel",
        setup,
        r#"
        globalThis.keep = new ReadableStream({ cancel: () => new Promise(() => {}) });
        globalThis.canceled = keep.cancel();
        "#,
    );
}

#[test]
fn stream_whose_pull_never_settles() {
    assert_released(
        "pending pull",
        setup,
        r#"
        globalThis.keep = new ReadableStream(
            { pull: () => new Promise(() => {}) },
            { highWaterMark: 4, size: (chunk) => (keep, chunk.byteLength) },
        );
        globalThis.read = keep.getReader().read();
        "#,
    );
}
