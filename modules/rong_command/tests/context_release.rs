//! A context whose module-scope code holds a child process is released once
//! the embedder drops it.
use rong_test::context_release::assert_released;

fn quick_exit() -> &'static str {
    if cfg!(windows) {
        r#"["cmd", "/c", "exit"]"#
    } else {
        r#"["true"]"#
    }
}

#[test]
fn exited_child_with_exit_callback_held_at_module_scope() {
    let script = format!(
        r#"
        const child = Rong.spawn({cmd}, {{ onExit() {{ return child; }} }});
        await child.exited;
        globalThis.keep = child;
        "#,
        cmd = quick_exit()
    );
    assert_released("Rong.spawn", rong_command::init, &script);
}
