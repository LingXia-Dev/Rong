//! A context whose module-scope code holds abort objects is released once the
//! embedder drops it, and abort objects made in a long-lived context are
//! collected.
use rong_test::context_release::{assert_bounded, assert_released};
use rong_test::*;

fn setup(ctx: &JSContext) -> JSResult<()> {
    rong_event::init(ctx)?;
    rong_exception::init(ctx)?;
    rong_abort::init(ctx)
}

#[test]
fn controller_held_at_module_scope() {
    assert_released(
        "AbortController",
        setup,
        "globalThis.keep = new AbortController();",
    );
}

#[test]
fn signal_held_at_module_scope() {
    assert_released(
        "AbortSignal",
        setup,
        "globalThis.keep = new AbortController().signal;",
    );
}

#[test]
fn aborted_signal_with_reason_held_at_module_scope() {
    assert_released(
        "aborted AbortSignal",
        setup,
        r#"
        const controller = new AbortController();
        controller.abort({ big: "x".repeat(1 << 20) });
        globalThis.keep = controller.signal;
        "#,
    );
}

#[test]
fn signal_with_abort_listener_held_at_module_scope() {
    assert_released(
        "AbortSignal with listener",
        setup,
        r#"
        const signal = new AbortController().signal;
        signal.addEventListener("abort", () => signal.reason);
        globalThis.keep = signal;
        "#,
    );
}

#[test]
fn timeout_signal_held_at_module_scope() {
    assert_released(
        "AbortSignal.timeout",
        setup,
        "globalThis.keep = AbortSignal.timeout(3600000);",
    );
}

#[test]
fn controllers_with_self_referencing_listeners_are_collected() {
    assert_bounded(
        "AbortController per request",
        setup,
        r#"
        for (let i = 0; i < 1000; i++) {
            const controller = new AbortController();
            const payload = "x".repeat(1024);
            controller.signal.addEventListener("abort", () => [controller, payload]);
        }
        "#,
        10,
        2 * 1024 * 1024,
    );
}
