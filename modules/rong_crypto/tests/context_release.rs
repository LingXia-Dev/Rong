//! A context whose module-scope code holds a CryptoKey is released once the
//! embedder drops it.
use rong_test::context_release::assert_released;
use rong_test::*;

fn setup(ctx: &JSContext) -> JSResult<()> {
    rong_crypto::init(ctx)
}

#[test]
fn random_bytes_control() {
    assert_released(
        "getRandomValues",
        setup,
        "globalThis.keep = crypto.getRandomValues(new Uint8Array(16));",
    );
}

#[test]
fn key_with_read_algorithm_held_at_module_scope() {
    assert_released(
        "CryptoKey",
        setup,
        r#"
        const key = await crypto.subtle.generateKey({ name: "HMAC", hash: "SHA-256" }, true, ["sign"]);
        key.algorithm;
        key.usages;
        globalThis.keep = key;
        "#,
    );
}
