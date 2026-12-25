//! A consumer in Rust takes a stream's receiver and outlives what the script,
//! or the embedder, keeps of it.
use rong_stream::{
    JSReadableStream, ReadableStream, readable_stream_take_receiver,
    writable_stream_to_sender_with_done,
};
use rong_test::*;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, mpsc::error::TryRecvError, oneshot};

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

#[test]
fn a_source_is_pulled_for_as_long_as_the_host_reads() {
    async_run!(|ctx: JSContext| async move {
        setup(&ctx)?;
        let stream: JSObject = ctx.eval(Source::from_bytes(
            r#"
            globalThis.pulls = 0;
            globalThis.canceled = 0;
            new ReadableStream({
                async pull(controller) {
                    await null;
                    controller.enqueue(new Uint8Array([pulls++]));
                },
                cancel() { canceled++; },
            })
            "#,
        ))?;
        let receiver = readable_stream_take_receiver(&*stream.borrow::<ReadableStream>()?);
        let mut receiver = receiver.expect("an unread stream has a receiver");
        drop(stream);
        ctx.runtime().run_gc();
        for expected in 0..40u8 {
            let chunk = tokio::time::timeout(Duration::from_secs(5), receiver.recv())
                .await
                .expect("the source is pulled")
                .expect("the stream is open")
                .expect("the stream does not fail");
            assert_eq!(chunk.as_ref(), [expected]);
        }
        // Nobody reads now: one chunk is kept ready, and no more.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(ctx.eval::<i32>(Source::from_bytes("pulls"))?, 41);
        drop(receiver);
        until(&ctx, "canceled === 1").await
    });
}

#[test]
fn a_source_that_keeps_nothing_ready_is_pulled_for_the_host() {
    async_run!(|ctx: JSContext| async move {
        setup(&ctx)?;
        let stream: JSObject = ctx.eval(Source::from_bytes(
            r#"
            new ReadableStream({
                pull(controller) { controller.enqueue(new Uint8Array([7])); },
            }, { highWaterMark: 0 })
            "#,
        ))?;
        let receiver = readable_stream_take_receiver(&*stream.borrow::<ReadableStream>()?);
        let mut receiver = receiver.expect("an unread stream has a receiver");
        for _ in 0..3 {
            let chunk = tokio::time::timeout(Duration::from_secs(5), receiver.recv())
                .await
                .expect("the source is pulled")
                .expect("the stream is open")
                .expect("the stream does not fail");
            assert_eq!(chunk.as_ref(), [7]);
        }
        Ok(())
    });
}

#[test]
fn streams_whose_pull_never_settles_are_collected() {
    async_run!(|ctx: JSContext| async move {
        setup(&ctx)?;
        ctx.eval::<()>(Source::from_bytes(
            r#"
            globalThis.pulls = 0;
            globalThis.kept = Array.from({ length: 64 }, () => {
                const source = {
                    pull() { pulls++; return new Promise(() => {}); },
                };
                source.stream = new ReadableStream(source);
                return source.stream;
            });
            globalThis.refs = kept.map((stream) => new WeakRef(stream));
            undefined;
            "#,
        ))?;
        until(&ctx, "pulls === 64").await?;
        ctx.eval::<()>(Source::from_bytes("kept = null; undefined;"))?;
        // JavaScriptCore scans the stack conservatively, so a few may stay.
        let most = "refs.filter((ref) => ref.deref() === undefined).length >= 32";
        // Apple's own JavaScriptCore cannot be told to collect: it does so from
        // its timers, seconds later, so it gets as long as in `tests/gc.rs`.
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(90) {
            tokio::time::sleep(Duration::from_millis(50)).await;
            rong_test::context_release::collect(ctx.runtime());
            if ctx.eval::<bool>(Source::from_bytes(most))? {
                return Ok(());
            }
        }
        let left = ctx.eval::<i32>(Source::from_bytes(
            "refs.filter((ref) => ref.deref() !== undefined).length",
        ))?;
        panic!("{left} of 64 streams are still there");
    });
}

/// A consumer on another thread, as an upload is, can take a chunk before the
/// stream has looked whether it was read.
#[test]
fn a_source_is_pulled_for_a_reader_on_another_thread() {
    async_run!(|ctx: JSContext| async move {
        setup(&ctx)?;
        let stream: JSObject = ctx.eval(Source::from_bytes(
            r#"
            globalThis.left = 20_000;
            new ReadableStream({
                pull(controller) {
                    if (left-- > 0) controller.enqueue(new Uint8Array(1));
                    else controller.close();
                },
            })
            "#,
        ))?;
        let receiver = readable_stream_take_receiver(&*stream.borrow::<ReadableStream>()?);
        let mut receiver = receiver.expect("an unread stream has a receiver");
        let (done, count) = oneshot::channel();
        std::thread::spawn(move || {
            let mut read = 0;
            let mut last = std::time::Instant::now();
            loop {
                match receiver.try_recv() {
                    Ok(_) => {
                        read += 1;
                        last = std::time::Instant::now();
                    }
                    Err(TryRecvError::Empty) if last.elapsed() < Duration::from_secs(5) => {
                        std::hint::spin_loop();
                    }
                    Err(_) => break,
                }
            }
            let _ = done.send(read);
        });
        assert_eq!(count.await.expect("the reader ends"), 20_000);
        Ok(())
    });
}
