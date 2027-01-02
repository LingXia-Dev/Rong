//! A worker runs on a thread of its own, under the guard its parent's guard gives it.
use rong::network::{NetworkAccessGuard, check_access, set_network_access_guard_scoped};
use rong_test::*;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Allows `allowed.example` alone, in workers too if it says so.
#[derive(Clone)]
struct Policy {
    covers_workers: bool,
}

impl NetworkAccessGuard for Policy {
    fn check_access(&self, domain: &str) -> JSResult<()> {
        if domain == "allowed.example" {
            return Ok(());
        }
        let message = format!("{domain} is not allowed");
        Err(HostError::new(rong::error::E_PERMISSION_DENIED, message).into())
    }

    fn worker_guard(&self) -> Option<Box<dyn NetworkAccessGuard + Send>> {
        self.covers_workers
            .then(|| Box::new(self.clone()) as Box<dyn NetworkAccessGuard + Send>)
    }
}

fn script(name: &str, source: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rong-worker-guard-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join(name);
    std::fs::write(&path, source).expect("worker script");
    path
}

/// What the worker `name` posts when its parent runs under `guard`.
fn posted(guard: Option<Policy>, name: &str, source: &str) -> String {
    rong_worker::set_initializer(|ctx| {
        rong_worker::init(ctx)?;
        let ask = JSFunc::new(ctx, |domain: String| match check_access(&domain) {
            Ok(()) => "allowed".to_owned(),
            Err(error) => error.to_string(),
        })?;
        ctx.global().set("ask", ask)?;
        Ok(())
    });
    let path = script(name, source);
    let start = format!(
        r#"new Promise((resolve, reject) => {{
            // A worker ends with its object.
            const worker = globalThis.worker = new Worker({:?});
            worker.onmessage = event => resolve(event.data);
            worker.onerror = error => reject(new Error(String(error?.message ?? error)));
        }})"#,
        path.to_string_lossy()
    );
    let result = Arc::new(Mutex::new(String::new()));
    let out = result.clone();
    async_run!(move |ctx: JSContext| async move {
        rong_worker::init(&ctx)?;
        let _guard = guard.map(|guard| set_network_access_guard_scoped(Box::new(guard)));
        let text: String = tokio::time::timeout(
            Duration::from_secs(20),
            ctx.eval_async(Source::from_bytes(start)),
        )
        .await
        .expect("the worker must answer")?;
        *out.lock().unwrap() = text;
        Ok(())
    });
    result.lock().unwrap().clone()
}

const ASK_BOTH: &str = r#"postMessage(ask("allowed.example") + ", " + ask("other.example"));"#;
const COVERED: &str = "allowed, E_PERMISSION_DENIED: other.example is not allowed";
const REFUSED: &str = "E_PERMISSION_DENIED: the host gives workers no network access";

#[test]
fn a_worker_runs_under_the_guard_it_is_given() {
    let guard = Policy {
        covers_workers: true,
    };
    assert_eq!(posted(Some(guard), "covered.js", ASK_BOTH), COVERED);
}

#[test]
fn a_guard_that_gives_none_leaves_workers_without_network() {
    let guard = Policy {
        covers_workers: false,
    };
    assert_eq!(
        posted(Some(guard), "uncovered.js", ASK_BOTH),
        format!("{REFUSED}, {REFUSED}")
    );
}

#[test]
fn a_worker_of_a_worker_is_covered_too() {
    let inner = script("inner.js", ASK_BOTH);
    let outer = format!(
        "const inner = globalThis.inner = new Worker({:?}); inner.onmessage = event => postMessage(event.data);",
        inner.to_string_lossy()
    );
    let guard = Policy {
        covers_workers: true,
    };
    assert_eq!(posted(Some(guard), "outer.js", &outer), COVERED);
}

#[test]
fn without_a_guard_workers_are_free() {
    assert_eq!(posted(None, "free.js", ASK_BOTH), "allowed, allowed");
}
