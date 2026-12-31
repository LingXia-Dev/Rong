# GitHub Workflows

## `ci.yml` (tests)

- **Trigger:** push to `master`, pull_request, and manual `workflow_dispatch`
- **Concurrency:** PR and branch runs cancel older in-progress runs for the same PR/ref, so the Actions page shows the latest relevant CI instead of stale queued attempts.
- **Scope:** a lightweight `scope` job classifies changed files. `docs/*`,
  `website/*`, `packages/*`, Markdown, and GitHub metadata changes do not run the Rust/JSC
  matrix. `docs/api`, `docs/skills`, `packages/rong_types`, `packages/skill`,
  and npm release script changes run only the npm package validation job.
  `packages/test` changes run both npm validation and the host-engine matrix
  because `UnitJSRunner` embeds that runtime. Workflow and local
  action changes run every scope so CI validates changes to itself, except
  `deploy-website.yml`, which only publishes the site. Manual
  `workflow_dispatch` also runs all scopes.
- **Runs:** for Rust/source changes, `cargo fmt` runs once (without the
  QuickJS-NG submodule), then each host matrix job runs `clippy` and `test`
  in the same workspace so setup and build artifacts are reused. Tests are
  batched into a few `cargo test` invocations (core integration tests, then
  module crates, with `rong_timer` isolated) instead of one invocation per
  file or crate. A separate lightweight QuickJS check runs on the workspace
  MSRV:
  - `quickjs` on Windows, Linux, and macOS
  - `jscore` on macOS using the system `JavaScriptCore.framework`
  - `jscore-source-*` on currently pinned macOS arm64, Linux, and Windows
    targets. The macOS Intel source consumer runs on `master` and
    `workflow_dispatch`, not on pull requests (scarce/slow runner). All
    source jobs are gated by pinned prebuilt artifact rows in
    `javascriptcore/sys/webkit-artifacts.tsv`
- **npm packaging:** builds the Rong type package, validates `docs/skills` +
  `docs/api` can generate self-contained installable skills through
  `packages/skill/bin/pack.mjs`, and tests/dry-packs `@rongjs/test`. TypeScript
  is installed reproducibly from the committed lockfile with lifecycle scripts
  disabled; the workflow runs the intended build exactly once.
- **Source backend behavior:** `jscore-source-*` is the production-style prebuilt consumer path. It downloads and caches the pinned artifact through `rong_jscore_sys/build.rs`; if no row exists for a supported target, CI fails instead of silently skipping.
- **Steps:** `cargo fmt --check` plus `cargo make clippy-engine` and `cargo make test-engine`. Clippy performs the same complete type-check, so a separate host `cargo check` would duplicate compilation without increasing target coverage.
- **Compile settings:** host jobs set `CARGO_INCREMENTAL=0` and
  `CARGO_PROFILE_{DEV,TEST}_DEBUG=line-tables-only` so rust-cache restores
  smaller artifacts and links faster. macOS bindgen uses Xcode's libclang
  instead of `brew install llvm` when that dylib is already on the image.
- **Hardening:** CI has read-only repository permissions, pins third-party actions by commit, uses the latest stable Rust for the main matrix plus Rust 1.95.0 for the explicit MSRV lane, uses versioned runner images, and applies explicit job/test timeouts. Monthly grouped Dependabot updates keep pinned actions and the type-package lockfile current.
- **No standalone Windows JSC workflow:** Windows source support is covered by
  `build-jsc-artifacts.yml` for producing artifacts and `CI`'s
  `jscore-source-x86_64-pc-windows-msvc` job for consuming them.

## `build-jsc-artifacts.yml` (JSC source prebuilds)

- **Trigger:** a pull request that changes `javascriptcore/sys/webkit-ref`; `workflow_dispatch` on a branch to retry.
- **Runs:** builds WebKit/JSCOnly for every target whose pin in `javascriptcore/sys/webkit-artifacts.tsv` is stale, reusing assets an earlier run uploaded, and uploads them to the release `scripts/webkit_pins.sh tag` names. Assets are never replaced.
- **Outputs:** commits the new TSV rows to the pull request and dispatches `CI` on it, since a push made with `GITHUB_TOKEN` starts no workflow.
- **Purpose:** produce the prebuilt source artifacts consumed by normal `jscore-source` builds. This keeps regular CI and local builds from compiling WebKit and keeps disk usage bounded to the downloaded artifact cache.
- **Guard:** `CI`'s `jsc-pins` job fails while the pins and `webkit-ref` disagree. See `javascriptcore/sys/README.md`.

## `harmony-self-hosted.yml` (Harmony self-hosted)

- **Trigger:** manual (`workflow_dispatch`)
- **Runs:** JSVM/OHOS `check`, `clippy`, and the Rust-side Harmony smoke-library build on a self-hosted runner with `OHOS_NDK_HOME`
- **Requirements:** runner labels `self-hosted` and `harmony`; intended for future local-runner coverage, not GitHub-hosted CI

## `release.yml` (manual package publish)

- **Trigger:** manual (`workflow_dispatch`)
- **Input:** `package_scope` controls the package family:
  - `all`: publish selected Rust crates and repo-maintained `@rongjs/*` npm packages
  - `rust`: publish selected Rust crates only
  - `npm`: publish repo-maintained `@rongjs/*` npm packages only
- **Input:** `rust_selection` is passed to `scripts/publish.sh`; examples:
  - `--crate rong_timer`
  - `--crate rong_jscore_sys --crate rong_jscore`
  - `--group engines`
  - `--changed-since v0.4.0`
- **Input:** `package_tags` controls package-level tags such as
  `rong_timer-v0.4.1` and `npm-rongjs-rong-v0.4.1`:
  - `auto`: create them for standalone package publishes, but use only the
    product tag when `product_release` is set
  - `always`: always create package tags
- **Input:** `product_release` optionally creates the repo-level `vX.Y.Z` tag
  and GitHub Release after all selected package jobs succeed. Product releases
  require `package_scope=all` and a complete Rust selection (`--changed`,
  `--group rust`, or `--group all`) so the product tag is a safe shared baseline
- **Runs:** publishes the selected package set and optionally creates the
  coordinated product release
- **Requirements:** run from `master`; package versions and `CHANGELOG.md` must
  already be updated when relevant

## Secrets

- `CARGO_REGISTRY_TOKEN` (required for publish)
- `GITHUB_TOKEN` (default Actions token; used for package/product tags and
  GitHub Releases)

npm publishing uses Trusted Publishing through GitHub Actions OIDC. Configure the
trusted publisher for each repo-maintained npm package in npm package settings;
do not configure token-based npm credentials for this workflow.

## Local testing

```bash
cargo make ci-verify
ENGINE=jscore cargo make ci-verify
RONG_JSC_SOURCE=1 ENGINE=jscore cargo make ci-verify
cargo make ci-verify-all
```

## Local hooks

```bash
git config --local core.hooksPath .githooks
./.githooks/pre-commit
./.githooks/pre-push
```

Local hooks are layered:

- `pre-commit`: `cargo fmt --all -- --check`
- `pre-push`: `cargo make pre-commit` (`fmt` + `check` + `clippy` with the default `quickjs` engine)

For local release steps, see `scripts/README.md`.
