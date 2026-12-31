//! A class with an `async` method: a script awaits Rust, and Rust awaits the script.

use rong_macro::{js_class, js_method};
use rong_test::*;
use std::path::PathBuf;
use tokio::fs;

#[js_class]
struct Notes {
    folder: PathBuf,
}

#[js_class]
impl Notes {
    #[js_method(constructor)]
    fn new(folder: String) -> Self {
        Self {
            folder: folder.into(),
        }
    }

    #[js_method]
    async fn read(&self, name: String) -> JSResult<String> {
        let path = self.folder.join(name);
        Ok(fs::read_to_string(path).await?)
    }
}

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("rong-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("a.txt"), "Hello, ").unwrap();
        std::fs::write(path.join("b.txt"), "world!").unwrap();
        Self(path)
    }

    fn path(&self) -> String {
        self.0.to_str().unwrap().to_owned()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn two_calls_on_one_instance_are_awaited_together() {
    let folder = Folder::new("async-class");
    async_run!(|ctx: JSContext| async move {
        ctx.register_class::<Notes>()?;
        ctx.global().set("folder", folder.path())?;

        let script = Source::from_bytes(
            r#"
            (async () => {
                const notes = new Notes(folder);
                const [a, b] = await Promise.all([
                    notes.read("a.txt"), notes.read("b.txt"),
                ]);
                return a + b;
            })()
            "#,
        );
        let text: String = ctx.eval_async(script).await?;
        assert_eq!(text, "Hello, world!");
        Ok(())
    });
}

#[test]
fn an_error_of_an_async_method_rejects_its_promise() {
    let folder = Folder::new("async-class-error");
    async_run!(|ctx: JSContext| async move {
        ctx.register_class::<Notes>()?;
        ctx.global().set("folder", folder.path())?;

        let script = Source::from_bytes(
            r#"
            (async () => {
                try {
                    await new Notes(folder).read("missing.txt");
                    return false;
                } catch (error) {
                    return error.code === "E_IO";
                }
            })()
            "#,
        );
        let rejected: bool = ctx.eval_async(script).await?;
        assert!(rejected);
        Ok(())
    });
}
