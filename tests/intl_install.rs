#![cfg(all(
    feature = "intl",
    any(feature = "quickjs", feature = "jscore", feature = "jsvm")
))]
//! `rong::intl::install` gives the primary engine an `Intl` only where it has
//! none, and reads the locale data only then.

use rong::{JSEngine, RongJS, Source, intl};
use std::cell::Cell;

const BLOB: &[u8] = include_bytes!("../intl/tests/data/intl-test.postcard");

#[test]
fn install_reads_the_data_only_for_an_engine_without_intl() {
    let rt = RongJS::runtime();
    let ctx = rt.context();
    let has_intl = || -> bool {
        ctx.eval(Source::from_bytes("typeof Intl === 'object'"))
            .unwrap()
    };
    let own = has_intl();
    let read = Cell::new(false);
    let settings = intl::IntlSettings {
        locale: Some("de-DE".into()),
        ..Default::default()
    };
    intl::install(
        &ctx,
        || {
            read.set(true);
            intl::IntlData::try_from_static_blob(BLOB)
        },
        settings,
    )
    .unwrap();
    assert_eq!(read.get(), !own);
    assert!(has_intl());
    if !own {
        let locale: String = ctx
            .eval(Source::from_bytes(
                "new Intl.NumberFormat().resolvedOptions().locale",
            ))
            .unwrap();
        assert_eq!(locale, "de-DE");
    }
}
