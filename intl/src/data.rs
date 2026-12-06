use icu::locale::fallback::LocaleFallbacker;
use icu::locale::{LocaleCanonicalizer, LocaleExpander};
use icu_provider::IterableDynamicDataProvider;
use icu_provider::buf::{AsDeserializingBufferProvider, DeserializingBufferProvider};
use icu_provider::prelude::*;
use icu_provider_blob::BlobDataProvider;
use rong_core::{HostError, JSResult, RongJSError};
use std::any::TypeId;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// A marker, and whether its ids with attributes count.
type LocaleListKey = (TypeId, bool);

/// An app's ICU4X locale data, loaded once from a data blob made by
/// `icu4x-datagen --format blob`. Cheap to clone: contexts of one app share it.
#[derive(Clone)]
pub struct IntlData(Rc<Inner>);

struct Inner {
    blob: BlobDataProvider,
    canonicalizer: LocaleCanonicalizer,
    expander: LocaleExpander,
    fallbacker: LocaleFallbacker,
    fallback_locale: std::cell::OnceCell<String>,
    /// A second blob, for markers the first leaves out (`with_supplement`).
    supplement: std::cell::OnceCell<BlobDataProvider>,
    /// [`IntlData::locales`] and [`IntlData::locales_any`] by marker. Listing walks every id
    /// the blob holds for the marker (thousands for the date patterns of a full blob), and
    /// every constructor and `supportedLocalesOf` asks again.
    locale_lists: RefCell<HashMap<LocaleListKey, Rc<[String]>>>,
}

impl IntlData {
    /// Loads a blob owned by the caller.
    pub fn try_from_blob(blob: Box<[u8]>) -> JSResult<Self> {
        let provider = BlobDataProvider::try_new_from_blob(blob).map_err(invalid)?;
        Self::new(provider)
    }

    /// Loads a blob that lives for the whole program, such as one included
    /// with `include_bytes!`, without copying it.
    pub fn try_from_static_blob(blob: &'static [u8]) -> JSResult<Self> {
        let provider = BlobDataProvider::try_new_from_static_blob(blob).map_err(invalid)?;
        Self::new(provider)
    }

    fn new(blob: BlobDataProvider) -> JSResult<Self> {
        let provider = blob.as_deserializing();
        // The blob decides: the extended likely subtags when it carries
        // them (73 KB), else the common ones. They differ only for languages
        // and scripts the common data has no entry for (`haw`, `ab`): their
        // likely region, which picks the default hour cycle and the
        // replacement for a split region (`ab-SU` is `ab-GE` with them,
        // `ab-RU` without).
        let expander = match LocaleExpander::try_new_extended_unstable(&provider) {
            Ok(expander) => expander,
            Err(e) if e.kind == DataErrorKind::MarkerNotFound => {
                LocaleExpander::try_new_common_unstable(&provider).map_err(invalid)?
            }
            Err(e) => return Err(invalid(e)),
        };
        let canonicalizer =
            LocaleCanonicalizer::try_new_with_expander_unstable(&provider, expander.clone())
                .map_err(invalid)?;
        let fallbacker =
            LocaleFallbacker::try_new_unstable(&blob.as_deserializing()).map_err(invalid)?;
        Ok(Self(Rc::new(Inner {
            blob,
            canonicalizer,
            expander,
            fallbacker,
            fallback_locale: std::cell::OnceCell::new(),
            supplement: std::cell::OnceCell::new(),
            locale_lists: RefCell::default(),
        })))
    }

    /// Declares the locale the app's blob falls back to when the host's
    /// locale is not in it, such as the app's source language; a service
    /// uses it when the blob holds data for it. Set once.
    ///
    /// Required for a blob that may lack the host's locale: without it each
    /// constructor falls back to the first locale the blob holds for it, so
    /// `Intl.NumberFormat` and `Intl.PluralRules` given no locale can resolve
    /// to different ones. With the host's locale in the blob they agree.
    pub fn with_fallback_locale(self, tag: &str) -> JSResult<Self> {
        let canonical = crate::locale::canonicalize(self.canonicalizer(), tag)
            .ok_or_else(|| invalid(format!("{tag} is not a locale")))?;
        match self.0.fallback_locale.get() {
            Some(set) if *set != canonical => {
                return Err(invalid(format!("its fallback locale is already {set}")));
            }
            Some(_) => {}
            None => {
                let _ = self.0.fallback_locale.set(canonical);
            }
        }
        Ok(self)
    }

    /// Adds a second blob that answers for the data markers this one lacks, such as the word
    /// break dictionaries an app ships only when it needs them (see `Intl.Segmenter`). A marker
    /// is read from one blob or the other, never merged, and the supported locales of each
    /// service still come from the first blob. Set once.
    pub fn with_supplement(self, blob: &'static [u8]) -> JSResult<Self> {
        let provider = BlobDataProvider::try_new_from_static_blob(blob).map_err(invalid)?;
        self.0
            .supplement
            .set(provider)
            .map_err(|_| invalid("it already has a supplement"))?;
        Ok(self)
    }

    pub(crate) fn fallback_locale(&self) -> Option<&str> {
        self.0.fallback_locale.get().map(String::as_str)
    }

    /// `locale` and the locales it falls back through, short of the root,
    /// as CLDR names them (`fr-CA`, `fr`).
    pub(crate) fn fallback_chain(&self, locale: &icu::locale::Locale) -> Vec<String> {
        let mut chain = self
            .0
            .fallbacker
            .for_config(Default::default())
            .fallback_for(DataLocale::from(locale));
        let mut out = Vec::new();
        while !chain.get().is_unknown() {
            out.push(chain.get().to_string());
            chain.step();
        }
        out
    }

    /// The locales the blob holds for `M` itself, short of the root, in the
    /// blob's (sorted) order.
    pub(crate) fn locales<M: DataMarker + 'static>(&self) -> Rc<[String]> {
        self.locale_list::<M>(false, || {
            self.0
                .blob
                .iter_ids_for_marker(M::INFO)
                .map(|ids| {
                    ids.into_iter()
                        .filter(|id| id.marker_attributes.is_empty() && !id.locale.is_unknown())
                        .map(|id| id.locale.to_string())
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    /// The locales the blob holds any data for `M` under, attributes or not,
    /// short of the root; sorted and without repeats.
    pub(crate) fn locales_any<M: DataMarker + 'static>(&self) -> Rc<[String]> {
        self.locale_list::<M>(true, || {
            let mut out: Vec<String> = self
                .0
                .blob
                .iter_ids_for_marker(M::INFO)
                .map(|ids| {
                    ids.into_iter()
                        .filter(|id| !id.locale.is_unknown())
                        .map(|id| id.locale.to_string())
                        .collect()
                })
                .unwrap_or_default();
            out.sort();
            out.dedup();
            out
        })
    }

    fn locale_list<M: 'static>(
        &self,
        any: bool,
        list: impl FnOnce() -> Vec<String>,
    ) -> Rc<[String]> {
        let key = (TypeId::of::<M>(), any);
        if let Some(found) = self.0.locale_lists.borrow().get(&key) {
            return found.clone();
        }
        let found: Rc<[String]> = list().into();
        self.0.locale_lists.borrow_mut().insert(key, found.clone());
        found
    }

    /// Whether `locale` or a locale it falls back to, short of the root, is
    /// among `held` (from [`Self::locales_any`]).
    pub(crate) fn falls_back_into(&self, locale: &icu::locale::Locale, held: &[String]) -> bool {
        self.fallback_chain(locale)
            .iter()
            .any(|l| held.binary_search(l).is_ok())
    }

    pub(crate) fn canonicalizer(&self) -> &LocaleCanonicalizer {
        &self.0.canonicalizer
    }

    /// Likely subtags, extended when the blob carries them.
    pub(crate) fn expander(&self) -> &LocaleExpander {
        &self.0.expander
    }

    /// The blob with locale fallback, for the ICU4X constructors.
    pub(crate) fn provider(&self) -> Provider<'_> {
        Provider {
            blob: &self.0.blob,
            supplement: self.0.supplement.get(),
            fallbacker: &self.0.fallbacker,
        }
    }

    /// Whether `M` has data for `locale` itself or a locale it falls back to
    /// short of the root: the [[AvailableLocales]] test for a service.
    pub(crate) fn has_locale<M: DataMarker>(&self, locale: &icu::locale::Locale) -> bool
    where
        for<'a> DeserializingBufferProvider<'a, BlobDataProvider>: DataProvider<M>,
    {
        let locale = DataLocale::from(locale);
        let request = DataRequest {
            id: DataIdentifierBorrowed::for_locale(&locale),
            ..Default::default()
        };
        DataProvider::<M>::load(&self.provider(), request)
            .is_ok_and(|res| res.metadata.locale.is_some_and(|l| !l.is_unknown()))
    }
}

/// The blob behind locale fallback: a request for `en-GB` is answered from
/// `en` when the blob holds no `en-GB` of its own. The response's metadata
/// names the locale that answered. A marker the blob lacks is read from the supplement.
pub(crate) struct Provider<'a> {
    blob: &'a BlobDataProvider,
    supplement: Option<&'a BlobDataProvider>,
    fallbacker: &'a LocaleFallbacker,
}

impl<M: DataMarker> DataProvider<M> for Provider<'_>
where
    for<'a> DeserializingBufferProvider<'a, BlobDataProvider>: DataProvider<M>,
{
    fn load(&self, req: DataRequest) -> Result<DataResponse<M>, DataError> {
        match (self.load_from(self.blob, req), self.supplement) {
            (Err(e), Some(supplement)) if e.kind == DataErrorKind::MarkerNotFound => {
                self.load_from(supplement, req)
            }
            (result, _) => result,
        }
    }
}

impl Provider<'_> {
    fn load_from<M: DataMarker>(
        &self,
        blob: &BlobDataProvider,
        req: DataRequest,
    ) -> Result<DataResponse<M>, DataError>
    where
        for<'a> DeserializingBufferProvider<'a, BlobDataProvider>: DataProvider<M>,
    {
        let blob = blob.as_deserializing();
        if M::INFO.is_singleton {
            return DataProvider::<M>::load(&blob, req);
        }
        let mut chain = self
            .fallbacker
            .for_config(M::INFO.fallback_config)
            .fallback_for(*req.id.locale);
        loop {
            let id = DataIdentifierBorrowed::for_marker_attributes_and_locale(
                req.id.marker_attributes,
                chain.get(),
            );
            let mut metadata = req.metadata;
            metadata.silent = true;
            match DataProvider::<M>::load(&blob, DataRequest { id, metadata }) {
                Ok(mut response) => {
                    response.metadata.locale = Some(*chain.get());
                    return Ok(response);
                }
                Err(e) if e.kind == DataErrorKind::IdentifierNotFound => {}
                Err(e) => return Err(e.with_req(M::INFO, req)),
            }
            if chain.get().is_unknown() {
                // Silent: a miss is often expected (a numbering system the
                // locale has no symbols for); callers report real gaps.
                let mut metadata = req.metadata;
                metadata.silent = true;
                let req = DataRequest {
                    id: req.id,
                    metadata,
                };
                return Err(DataErrorKind::IdentifierNotFound.with_req(M::INFO, req));
            }
            chain.step();
        }
    }
}

fn invalid(e: impl std::fmt::Display) -> RongJSError {
    HostError::new(
        rong_core::error::E_INVALID_ARG,
        format!("Intl data blob cannot be used: {e}"),
    )
    .into()
}
