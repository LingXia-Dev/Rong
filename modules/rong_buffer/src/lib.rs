mod blob;
mod file;

pub use blob::Blob;
pub use file::File;

use rong::*;

pub fn init(ctx: &JSContext) -> JSResult<()> {
    ctx.register_class::<Blob>()?;
    ctx.register_class::<File>()?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rong_test::*;

    #[test]
    fn test_path() {
        async_run!(|ctx: JSContext| async move {
            rong_encoding::init(&ctx)?;
            rong_console::init(&ctx)?;
            rong_assert::init(&ctx)?;
            init(&ctx)?;

            let passed = UnitJSRunner::load_script(&ctx, "buffer.js")
                .await?
                .run()
                .await?;
            assert!(passed);

            Ok(())
        });
    }

    // `run` gives a bare context with no task executor, like a host that
    // pumps microtasks itself; a read that spawned work would panic here.
    #[test]
    fn reads_settle_without_task_executor() {
        run(|ctx| {
            init(ctx)?;
            ctx.eval::<()>(Source::from_bytes(
                r#"
                globalThis.out = {};
                const blob = new Blob(["héllo"]);
                blob.text().then((v) => { out.text = v; });
                blob.arrayBuffer().then((v) => { out.size = v.byteLength; });
                blob.slice(0, 1).bytes().then((v) => { out.bytes = Array.from(v).join(); });
                const file = new File([new Uint8Array([0xff])], "bad.bin");
                file.text().then((v) => { out.fileText = v.charCodeAt(0) + ":" + v.length; });
                file.bytes().then((v) => { out.fileBytes = Array.from(v).join(); });
                "#,
            ))?;
            ctx.runtime().run_pending_jobs();
            let out: String = ctx.eval(Source::from_bytes("JSON.stringify(out)"))?;
            assert_eq!(
                out,
                r#"{"text":"héllo","size":6,"bytes":"104","fileText":"65533:1","fileBytes":"255"}"#
            );
            Ok(())
        });
    }
}
