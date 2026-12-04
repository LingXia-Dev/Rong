//! A context whose module-scope code holds a Worker with handlers is released
//! once the embedder drops it and the worker is terminated.
use rong_test::context_release::assert_released;

#[test]
fn terminated_worker_with_handler_held_at_module_scope() {
    let dir = std::env::temp_dir().join(format!("rong-worker-release-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("worker.js");
    std::fs::write(&path, "self.onmessage = () => {};").expect("worker script");
    let script = format!(
        r#"
        const worker = new Worker({path:?});
        worker.onmessage = () => worker;
        worker.terminate();
        globalThis.keep = worker;
        "#,
        path = path.to_string_lossy()
    );
    assert_released("Worker", rong_worker::init, &script);
}
