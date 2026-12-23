//! A consumer in Rust takes a stream's receiver and outlives what the script,
//! or the embedder, keeps of it.
use rong_stream::{
    JSReadableStream, ReadableStream, readable_stream_take_receiver,
    writable_stream_to_sender_with_done,
};
use rong_test::*;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

fn setup(ctx: &JSContext) -> JSResult<()> {
    rong_event::init(ctx)?;
    rong_exception::init(ctx)?;
    rong_abort::init(ctx)?;
    rong_encoding::init(ctx)?;
    rong_stream::init(ctx)
}

/// Evaluates `script` until it answers `true`.
async fn until(ctx: &JSContext, script: &str) -> JSResult<()> {
    for _ in 0..500 {
        if ctx.eval::<bool>(Source::from_bytes(script))? {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("never true: {script}");
}

#[test]
fn dropping_the_receiver_cancels_a_stream_nobody_else_keeps() {
    async_run!(|ctx: JSContext| async move {
        setup(&ctx)?;
        let stream: JSObject = ctx.eval(Source::from_bytes(
            r#"
            globalThis.calls = 0;
            new ReadableStream({
                start(controller) { this.controller = controller; },
                cancel() { calls += 1; },
            })
            "#,
        ))?;
        let receiver = readable_stream_take_receiver(&*stream.borrow::<ReadableStream>()?);
        drop(stream);
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(ctx.eval::<bool>(Source::from_bytes("calls === 0"))?);
        drop(receiver.expect("an unread stream has a receiver"));
        until(&ctx, "calls === 1").await
    });
}

#[test]
fn every_chunk_arrives_after_the_context_is_gone() {
    async_run!(|ctx: JSContext| async move {
        setup(&ctx)?;
        // More than the stream's channel holds.
        let stream: JSObject = ctx.eval(Source::from_bytes(
            r#"
            new ReadableStream({
                start(controller) {
                    for (let i = 0; i < 40; i++) controller.enqueue(new Uint8Array([i]));
                    controller.close();
                },
            })
            "#,
        ))?;
        let receiver = readable_stream_take_receiver(&*stream.borrow::<ReadableStream>()?);
        let mut receiver = receiver.expect("an unread stream has a receiver");
        drop(stream);
        drop(ctx);
        let mut read = Vec::new();
        while let Some(chunk) = tokio::time::timeout(Duration::from_secs(5), receiver.recv())
            .await
            .expect("the stream must end")
        {
            read.extend_from_slice(&chunk.expect("the stream does not fail"));
        }
        assert_eq!(read, (0..40).collect::<Vec<u8>>());
        Ok(())
    });
}

#[test]
fn an_open_stream_ends_with_its_context() {
    async_run!(|ctx: JSContext| async move {
        setup(&ctx)?;
        let stream: JSObject = ctx.eval(Source::from_bytes(
            r#"
            new ReadableStream({
                start(controller) {
                    globalThis.controller = controller;
                    controller.enqueue(new Uint8Array([7]));
                },
            })
            "#,
        ))?;
        let receiver = readable_stream_take_receiver(&*stream.borrow::<ReadableStream>()?);
        let mut receiver = receiver.expect("an unread stream has a receiver");
        drop(stream);
        drop(ctx);
        let mut chunks = 0;
        while let Some(chunk) = tokio::time::timeout(Duration::from_secs(5), receiver.recv())
            .await
            .expect("the stream must end")
        {
            chunk.expect("the stream does not fail");
            chunks += 1;
        }
        assert_eq!(chunks, 1);
        Ok(())
    });
}

#[test]
fn a_host_stream_canceled_before_it_is_read_is_not_locked() {
    async_run!(|ctx: JSContext| async move {
        setup(&ctx)?;
        let stream = JSReadableStream::from_async_reader(&ctx, &b"unread"[..], 16)?;
        ctx.global().set("stream", stream.into_object())?;
        let outcome: String = ctx
            .eval_async(Source::from_bytes(
                r#"
                (async () => {
                    await stream.cancel();
                    const locked = stream.locked;
                    const { done } = await stream.getReader().read();
                    return `${locked} ${done}`;
                })()
                "#,
            ))
            .await?;
        assert_eq!(outcome, "false true");
        Ok(())
    });
}

#[test]
fn a_pipe_reports_a_native_sink_that_fails_on_its_last_write() {
    async_run!(|ctx: JSContext| async move {
        setup(&ctx)?;
        let (tx, mut rx) = mpsc::channel(16);
        let (done_tx, done_rx) = oneshot::channel();
        rong::spawn_local(async move {
            while rx.recv().await.is_some() {}
            let _ = done_tx.send(Err("disk full".to_string()));
        });
        let sink = Class::lookup::<rong_stream::WritableStream>(&ctx)?
            .instance(writable_stream_to_sender_with_done(tx, done_rx));
        ctx.global().set("sink", sink)?;
        let outcome: String = ctx
            .eval_async(Source::from_bytes(
                r#"
                new ReadableStream({
                    start(controller) {
                        controller.enqueue(new Uint8Array(1));
                        controller.close();
                    },
                }).pipeTo(sink).then(() => "resolved", (error) => error.message)
                "#,
            ))
            .await?;
        assert!(outcome.contains("disk full"), "{outcome}");
        Ok(())
    });
}
