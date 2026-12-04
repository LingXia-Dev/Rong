//! A context whose module-scope code registered a cron job is released once
//! the embedder drops it.
use rong_test::context_release::assert_released;

#[test]
fn cron_job_held_at_module_scope() {
    assert_released(
        "Rong.cron",
        rong_cron::init,
        r#"
        const payload = "x".repeat(1 << 20);
        globalThis.keep = Rong.cron("0 0 1 1 *", () => payload);
        "#,
    );
}

#[test]
fn cron_parse_control() {
    assert_released(
        "Rong.cron.parse",
        rong_cron::init,
        r#"globalThis.keep = Rong.cron.parse("0 0 1 1 *", new Date());"#,
    );
}
