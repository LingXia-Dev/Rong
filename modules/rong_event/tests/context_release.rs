//! A context whose module-scope code holds event objects is released once the
//! embedder drops it, and listeners added in a long-lived context are collected
//! with their targets.
use rong_test::context_release::{assert_bounded, assert_released};
use rong_test::*;

fn setup(ctx: &JSContext) -> JSResult<()> {
    rong_event::init(ctx)
}

#[test]
fn plain_object_control() {
    assert_released("plain object", setup, "globalThis.keep = { a: [1, 2, 3] };");
}

#[test]
fn event_target_without_listeners_held_at_module_scope() {
    assert_released("EventTarget", setup, "globalThis.keep = new EventTarget();");
}

#[test]
fn event_target_with_listener_held_at_module_scope() {
    assert_released(
        "EventTarget with listener",
        setup,
        r#"
        const target = new EventTarget();
        target.addEventListener("ping", () => target);
        globalThis.keep = target;
        "#,
    );
}

#[test]
fn custom_event_detail_held_at_module_scope() {
    assert_released(
        "CustomEvent detail",
        setup,
        r#"globalThis.keep = new CustomEvent("ping", { detail: { self: globalThis } });"#,
    );
}

#[test]
fn targets_with_self_referencing_listeners_are_collected() {
    assert_bounded(
        "EventTarget per request",
        setup,
        r#"
        for (let i = 0; i < 1000; i++) {
            const target = new EventTarget();
            const payload = "x".repeat(1024);
            target.addEventListener("ping", () => [target, payload]);
        }
        "#,
        10,
        2 * 1024 * 1024,
    );
}
