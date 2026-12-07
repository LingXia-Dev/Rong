//! A Rust receiver of an abort sees it, with its reason, however the signal
//! came to be aborted and whatever became of the signal's JS object.
use rong_abort::AbortSignal;
use rong_test::*;
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(2);

fn setup(ctx: &JSContext) -> JSResult<()> {
    rong_event::init(ctx)?;
    rong_exception::init(ctx)?;
    rong_abort::init(ctx)
}

/// Control: a signal made aborted resolves a receiver subscribed afterwards.
#[test]
fn an_aborted_signal_resolves_a_later_receiver() {
    async_run!(|ctx: JSContext| async move {
        setup(&ctx)?;
        let signal: JSObject = ctx.eval(Source::from_bytes(r#"AbortSignal.abort("why")"#))?;
        let mut receiver = signal.borrow::<AbortSignal>()?.subscribe();
        let reason = tokio::time::timeout(WAIT, receiver.recv(&ctx))
            .await
            .expect("an aborted signal must resolve recv()");
        assert_eq!(reason.to_rust::<String>()?, "why");
        Ok(())
    });
}

/// `AbortSignal.any` of an already aborted signal is aborted itself, for Rust
/// receivers too: fetch and pipeTo learn of an abort only through them.
#[test]
fn any_of_an_aborted_signal_resolves_a_later_receiver() {
    async_run!(|ctx: JSContext| async move {
        setup(&ctx)?;
        let signal: JSObject = ctx.eval(Source::from_bytes(
            r#"AbortSignal.any([AbortSignal.abort("why")])"#,
        ))?;
        let mut receiver = signal.borrow::<AbortSignal>()?.subscribe();
        let reason = tokio::time::timeout(WAIT, receiver.recv(&ctx))
            .await
            .expect("any() of an aborted signal must resolve recv()");
        assert_eq!(reason.to_rust::<String>()?, "why");
        Ok(())
    });
}

/// The operation a receiver belongs to (a response body being read, a pipe)
/// often outlives every other reference to the signal, as with
/// `fetch(url, { signal: AbortSignal.timeout(ms) })`. A receiver that keeps
/// the signal still gets the reason.
#[test]
fn a_receiver_that_keeps_the_signal_gets_the_reason_after_its_caller_let_go() {
    async_run!(|ctx: JSContext| async move {
        setup(&ctx)?;
        let signal: JSObject = ctx.eval(Source::from_bytes(r#"AbortSignal.abort("why")"#))?;
        let mut receiver = signal
            .borrow::<AbortSignal>()?
            .subscribe()
            .keep_signal(&signal);
        drop(signal);
        ctx.runtime().run_gc();

        let reason = tokio::time::timeout(WAIT, receiver.recv(&ctx))
            .await
            .expect("an aborted signal must resolve recv()");
        assert!(
            !reason.is_undefined(),
            "the abort reason was lost with the signal's JS object"
        );
        assert_eq!(reason.to_rust::<String>()?, "why");
        Ok(())
    });
}
