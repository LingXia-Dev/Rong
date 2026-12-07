//! A context whose module-scope code keeps decoders mid-stream, after reading
//! a DataView, is released once the embedder drops it.
use rong_test::context_release::assert_released;
use rong_test::*;

fn setup(ctx: &JSContext) -> JSResult<()> {
    rong_encoding::init(ctx)
}

#[test]
fn decoders_mid_stream_held_at_module_scope() {
    assert_released(
        "TextDecoder",
        setup,
        r#"
        const utf8 = new TextDecoder();
        utf8.decode(new DataView(new Uint8Array([0x41, 0xe4, 0xbd]).buffer, 1, 2), { stream: true });
        const gbk = new TextDecoder("gbk", { fatal: true });
        gbk.decode(new DataView(new Uint8Array([0xd6]).buffer), { stream: true });
        const sjis = new TextDecoder("shift_jis");
        sjis.decode(new Uint8Array([0x93]), { stream: true });
        globalThis.keep = { utf8, gbk, sjis, encoder: new TextEncoder() };
        "#,
    );
}
