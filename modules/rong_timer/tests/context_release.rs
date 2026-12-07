//! A context with timers still pending is released once the embedder drops
//! it: the registry keeps callbacks only until the context shuts down.
use rong_test::context_release::assert_released;

#[test]
fn pending_interval() {
    assert_released(
        "pending setInterval",
        rong_timer::init,
        r#"
        const payload = "x".repeat(1 << 20);
        globalThis.keep = setInterval(() => [payload, globalThis], 3_600_000);
        "#,
    );
}

#[test]
fn pending_timeout() {
    assert_released(
        "pending setTimeout",
        rong_timer::init,
        r#"
        const payload = "x".repeat(1 << 20);
        setTimeout(() => [payload, globalThis], 3_600_000);
        "#,
    );
}

#[test]
fn interval_that_has_fired() {
    assert_released(
        "fired setInterval",
        rong_timer::init,
        r#"
        let ticks = 0;
        await new Promise((resolve) => {
            globalThis.keep = setInterval(() => { if (++ticks === 2) resolve(); }, 1);
        });
        "#,
    );
}

#[test]
fn cleared_timers_control() {
    assert_released(
        "cleared timers",
        rong_timer::init,
        r#"
        clearInterval(setInterval(() => globalThis, 10));
        clearTimeout(setTimeout(() => globalThis, 10));
        "#,
    );
}
