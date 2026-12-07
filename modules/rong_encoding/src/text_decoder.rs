//! # TextDecoder Implementation
//!
//! This module provides a Rust implementation of the JavaScript `TextDecoder` interface,
//! as defined by the [Encoding Standard](https://encoding.spec.whatwg.org/).
//!
//! ## Features
//!
//! - **UTF-8 Support**: Currently only UTF-8 encoding is supported.
//! - **Streaming**: `decode(input, { stream: true })` keeps an incomplete trailing sequence
//!   for the next call; a call without `stream` flushes it.
//! - **BOM Handling**: Skips a UTF-8 BOM at the start of a stream unless `ignoreBOM` is `true`.
//! - **Fatal Mode**: Throws errors on invalid UTF-8 sequences when `fatal` is `true`, otherwise
//!   replaces each maximal invalid subpart with U+FFFD.
//!
//! ## Limitations
//!
//! - Only UTF-8 encoding is supported. Other encodings will result in a `TypeError`.

use std::cell::{Cell, RefCell};

use rong::{function::Optional, *};

#[derive(Default)]
struct TextDecoderOptions {
    fatal: bool,
    ignore_bom: bool,
}

#[js_class]
pub struct TextDecoder {
    // TextDecoder supports different encodings, but we only implement UTF-8 for now
    encoding: &'static str,
    /// Whether to throw errors on invalid UTF-8 sequences.
    fatal: bool,
    /// Whether to ignore the UTF-8 BOM (Byte Order Mark).
    ignore_bom: bool,
    /// Bytes of an incomplete sequence held back by a streaming call.
    pending: RefCell<Vec<u8>>,
    bom_seen: Cell<bool>,
    /// The previous call streamed, so this one continues its stream.
    do_not_flush: Cell<bool>,
}

#[js_class]
impl TextDecoder {
    /// Creates a new `TextDecoder` instance.
    ///
    /// # Arguments
    ///
    /// * `label` - The encoding label (currently only "utf-8" is supported).
    /// * `options` - Configuration options (`fatal` and `ignoreBOM`).
    ///
    /// # Errors
    ///
    /// Returns a `TypeError` if an unsupported encoding is specified.
    #[js_method(constructor)]
    fn new(label: Optional<Coerced<String>>, options: Optional<JSObject>) -> JSResult<Self> {
        let label = Optional(label.0.map(Coerced::into_inner));
        // Only support UTF-8 encoding for now
        if let Some(label) = label.0 {
            let label = label.to_lowercase();
            // Check if the encoding is supported
            match label.as_str() {
                "utf-8" | "utf8" | "" => {}
                _ => {
                    return Err(HostError::new(
                        rong::error::E_INVALID_ARG,
                        format!("Unsupported encoding: {}", label),
                    )
                    .with_name("TypeError")
                    .into());
                }
            }
        }

        let mut opts = TextDecoderOptions::default();
        if let Some(options) = options.0 {
            if let Ok(fatal) = options.get::<_, bool>("fatal") {
                opts.fatal = fatal;
            }
            if let Ok(ignore_bom) = options.get::<_, bool>("ignoreBOM") {
                opts.ignore_bom = ignore_bom;
            }
        }

        Ok(Self {
            encoding: "utf-8",
            fatal: opts.fatal,
            ignore_bom: opts.ignore_bom,
            pending: RefCell::new(Vec::new()),
            bom_seen: Cell::new(false),
            do_not_flush: Cell::new(false),
        })
    }

    /// Gets the encoding used by the decoder.
    #[js_method(getter, enumerable)]
    fn encoding(&self) -> String {
        self.encoding.to_string()
    }

    /// Gets whether the decoder is in fatal mode.
    #[js_method(getter, enumerable)]
    fn fatal(&self) -> bool {
        self.fatal
    }

    /// Gets whether the decoder ignores the BOM.
    #[js_method(getter, enumerable, rename = "ignoreBOM")]
    fn ignore_bom(&self) -> bool {
        self.ignore_bom
    }

    /// Decodes the given input into a string.
    ///
    /// # Arguments
    ///
    /// * `input` - The input data (`ArrayBuffer`, `TypedArray` or `DataView`).
    /// * `options` - `stream: true` holds back an incomplete trailing sequence for the next call.
    ///
    /// # Errors
    ///
    /// Returns a `TypeError` if the input is invalid or if an invalid UTF-8 sequence is encountered in fatal mode.
    #[js_method]
    fn decode(&self, input: Optional<JSObject>, options: Optional<JSValue>) -> JSResult<String> {
        let stream = dictionary_flag(options.0.as_ref(), "stream")?;

        // Get the bytes from input
        let input = if let Some(input) = input.0 {
            if let Some(typed_array) = AnyJSTypedArray::from_object(input.clone()) {
                // Get bytes from TypedArray
                if let Some(bytes) = typed_array.as_bytes() {
                    bytes.to_vec()
                } else {
                    return Err(
                        HostError::new(rong::error::E_INVALID_ARG, "Invalid TypedArray")
                            .with_name("TypeError")
                            .into(),
                    );
                }
            } else if let Some(buffer) = JSArrayBuffer::from_object(input.clone()) {
                // Get bytes from ArrayBuffer
                buffer.as_bytes().to_vec()
            } else if let Some(bytes) = data_view_bytes(&input)? {
                bytes
            } else {
                return Err(HostError::new(
                    rong::error::E_INVALID_ARG,
                    "Input must be an ArrayBuffer or ArrayBufferView",
                )
                .with_name("TypeError")
                .into());
            }
        } else {
            Vec::new() // Empty input returns empty byte vector
        };

        if !self.do_not_flush.get() {
            self.pending.borrow_mut().clear();
            self.bom_seen.set(false);
        }
        self.do_not_flush.set(stream);

        let mut bytes = std::mem::take(&mut *self.pending.borrow_mut());
        bytes.extend_from_slice(&input);

        // A fatal error leaves the stream as it is, as the standard does: the
        // bytes after the error stay queued and the BOM state is kept.
        let (mut text, rest) = match decode_utf8(&bytes, stream, self.fatal) {
            Ok(decoded) => decoded,
            Err(unread) => {
                *self.pending.borrow_mut() = unread;
                return Err(HostError::new(
                    rong::error::E_INVALID_DATA,
                    "The encoded data was not valid utf-8",
                )
                .with_name("TypeError")
                .into());
            }
        };
        *self.pending.borrow_mut() = rest;

        // The BOM is the stream's first code point, so it is judged only once
        // a code point has been decoded.
        if !self.ignore_bom && !self.bom_seen.get() && !text.is_empty() {
            self.bom_seen.set(true);
            if text.starts_with('\u{FEFF}') {
                text.drain(..'\u{FEFF}'.len_utf8());
            }
        }
        Ok(text)
    }
}

/// UTF-8 decodes `bytes`, replacing each maximal invalid subpart with U+FFFD.
/// When `fatal`, the first invalid subpart is an error carrying the bytes after
/// it. When `stream`, an incomplete sequence at the end is returned undecoded.
fn decode_utf8(bytes: &[u8], stream: bool, fatal: bool) -> Result<(String, Vec<u8>), Vec<u8>> {
    let mut text = String::with_capacity(bytes.len());
    let mut rest = bytes;
    loop {
        match std::str::from_utf8(rest) {
            Ok(valid) => {
                text.push_str(valid);
                return Ok((text, Vec::new()));
            }
            Err(error) => {
                let (valid, after) = rest.split_at(error.valid_up_to());
                // SAFETY: `from_utf8` validated the bytes up to `valid_up_to`.
                text.push_str(unsafe { std::str::from_utf8_unchecked(valid) });
                match error.error_len() {
                    Some(len) => {
                        if fatal {
                            return Err(after[len..].to_vec());
                        }
                        text.push('\u{FFFD}');
                        rest = &after[len..];
                    }
                    None if stream => return Ok((text, after.to_vec())),
                    None => {
                        if fatal {
                            return Err(Vec::new());
                        }
                        text.push('\u{FFFD}');
                        return Ok((text, Vec::new()));
                    }
                }
            }
        }
    }
}

/// Reads a boolean member of an options dictionary with ToBoolean; `null`
/// and `undefined` are an empty dictionary.
fn dictionary_flag(options: Option<&JSValue>, name: &str) -> JSResult<bool> {
    let Some(options) = options.filter(|value| !value.is_null()) else {
        return Ok(false);
    };
    let Some(options) = options.clone().into_object() else {
        return Err(HostError::new(
            rong::error::E_INVALID_ARG,
            "The options argument must be an object",
        )
        .with_name("TypeError")
        .into());
    };
    // A missing member reads as undefined, which ToBoolean makes false.
    Ok(options
        .get_opt::<_, JSValue>(name)?
        .is_some_and(|value| to_boolean(&value)))
}

fn to_boolean(value: &JSValue) -> bool {
    match value.type_of() {
        JSValueType::Undefined | JSValueType::Null => false,
        JSValueType::Boolean => value.clone().to_rust::<bool>().unwrap_or(false),
        JSValueType::Number => value
            .clone()
            .to_rust::<f64>()
            .is_ok_and(|n| n != 0.0 && !n.is_nan()),
        JSValueType::String => value
            .clone()
            .to_rust::<String>()
            .is_ok_and(|s| !s.is_empty()),
        JSValueType::BigInt => value.to_string_coerced().is_ok_and(|s| s != "0"),
        _ => true,
    }
}

/// `DataView` getters captured before application code runs, so a shadowed
/// property cannot misreport the view.
struct DataViewAccess {
    buffer: JSFunc,
    offset: JSFunc,
    length: JSFunc,
}

/// The bytes a `DataView` covers; `None` when `object` is not a `DataView`.
fn data_view_bytes(object: &JSObject) -> JSResult<Option<Vec<u8>>> {
    let ctx = object.context();
    let Some(access) = ctx.get_state::<DataViewAccess>() else {
        return Ok(None);
    };
    let Ok(buffer) = access.buffer.call::<_, JSObject>(Some(object.clone()), ()) else {
        return Ok(None);
    };
    let Some(buffer) = JSArrayBuffer::from_object(buffer) else {
        return Ok(None);
    };
    let offset = access.offset.call::<_, f64>(Some(object.clone()), ())? as usize;
    let length = access.length.call::<_, f64>(Some(object.clone()), ())? as usize;
    let bytes = offset
        .checked_add(length)
        .and_then(|end| buffer.as_slice().get(offset..end))
        .ok_or_else(|| {
            HostError::new(rong::error::E_OUT_OF_RANGE, "DataView exceeds its buffer")
                .with_name("RangeError")
        })?;
    Ok(Some(bytes.to_vec()))
}

pub(crate) fn init(ctx: &JSContext) -> JSResult<()> {
    ctx.register_class::<TextDecoder>()?;
    if ctx.get_state::<DataViewAccess>().is_none() {
        let getters: JSArray = ctx.eval(Source::from_bytes(
            "['buffer', 'byteOffset', 'byteLength'].map(name => Object.getOwnPropertyDescriptor(DataView.prototype, name).get)",
        ))?;
        ctx.set_state(DataViewAccess {
            buffer: getters.get(0)?,
            offset: getters.get(1)?,
            length: getters.get(2)?,
        });
    }
    Ok(())
}
