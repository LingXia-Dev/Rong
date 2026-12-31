// Samples with no single place in the repository to take them from. They follow the tests and documents named here.
import { fence } from './lib/repo.mjs';

export const readFile = [
  fence('docs/skills/rong-module-author/references/functions.md', 'async fn read_file').split('\n').filter((l) => !l.startsWith('use ')).join('\n').trim()
    .replace(/\.map_err\(\|e\| (.*)\)$/m, '.map_err(|e| {\n            $1\n        })')
    .replace('rong::error::E_IO', 'E_IO'),
  '',
  // rong_cli/src/main.rs registers `exit` the same way.
  'ctx.global().set("readFile", JSFunc::new(&ctx, read_file)?)?;',
].join('\n');

export const readFileJs = `try {
  const notes = await readFile("notes.txt");
  console.log(notes);
} catch (error) {
  console.log(error.code); // "E_IO"
}`;

// README.md, "Execution timeouts", with the loop of tests/interrupt.rs.
export const endless = `let result = rong
    .call_with_timeout(
        Duration::from_secs(1),
        |runtime, _receiver| async move {
            let ctx = runtime.context();
            ctx.eval::<i32>(Source::from_bytes("while (true) {}"))
        },
    )
    .await;

assert!(result.unwrap_err().is_timeout());`;

export const sharedPool = `let pool = Rong::<RongJS>::builder()
    .shared()
    .workers(3)
    .build()?;`;

export const pinnedPool = `let pool = Rong::<RongJS>::builder()
    .pinned::<String, usize>()
    .workers(3)
    .build()?;`;

export const install = `rong_modules::init(&ctx, ["http", "console"])?;`;
