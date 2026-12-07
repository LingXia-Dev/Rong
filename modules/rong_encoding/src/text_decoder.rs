//! # TextDecoder Implementation
//!
//! The JavaScript `TextDecoder` interface of the
//! [Encoding Standard](https://encoding.spec.whatwg.org/), decoding through
//! `encoding_rs`.
//!
//! - **Encodings**: every encoding of the standard. Unknown labels, and the
//!   labels of `replacement`, throw a `RangeError`.
//! - **Streaming**: `decode(input, { stream: true })` keeps an incomplete
//!   trailing sequence for the next call; a call without `stream` flushes it.
//! - **BOM**: the encoding's own BOM is skipped at the start of a stream
//!   unless `ignoreBOM` is `true`.
//! - **Fatal**: invalid input throws a `TypeError` when `fatal` is `true`;
//!   otherwise it is replaced with U+FFFD.

use std::{cell::RefCell, rc::Rc};

use encoding_rs::{CoderResult, Decoder, DecoderResult, Encoding};
use rong::{function::Optional, *};

#[js_class]
pub struct TextDecoder {
    encoding: &'static Encoding,
    /// Whether to throw errors on invalid input.
    fatal: bool,
    /// Whether to keep a BOM at the start of the stream.
    ignore_bom: bool,
    /// The decoder of a stream in progress: set by a streaming call, dropped
    /// by a call without `stream`.
    // Shared: a js_class is Clone, and every clone stands for the same JS object.
    decoder: Rc<RefCell<Option<Decoder>>>,
    /// Input after a fatal error in a streaming call, decoded by the next call.
    unread: Rc<RefCell<Vec<u8>>>,
}

#[js_class]
impl TextDecoder {
    /// Creates a new `TextDecoder` instance.
    ///
    /// # Arguments
    ///
    /// * `label` - An encoding label of the Encoding standard; UTF-8 by default.
    /// * `options` - Configuration options (`fatal` and `ignoreBOM`).
    ///
    /// # Errors
    ///
    /// Returns a `RangeError` for an unknown label or one of `replacement`.
    #[js_method(constructor)]
    fn new(label: Optional<Coerced<String>>, options: Optional<JSValue>) -> JSResult<Self> {
        let encoding = match label.0 {
            Some(label) => {
                Encoding::for_label_no_replacement(label.0.as_bytes()).ok_or_else(|| {
                    HostError::new(
                        rong::error::E_NOT_SUPPORTED,
                        format!(
                            "The encoding label provided ('{}') is not supported",
                            label.0
                        ),
                    )
                    .with_name("RangeError")
                })?
            }
            None => encoding_rs::UTF_8,
        };

        let options = options.0.as_ref();
        let fatal = dictionary_flag(options, "fatal")?;
        let ignore_bom = dictionary_flag(options, "ignoreBOM")?;

        Ok(Self {
            encoding,
            fatal,
            ignore_bom,
            decoder: Rc::new(RefCell::new(None)),
            unread: Rc::new(RefCell::new(Vec::new())),
        })
    }

    /// The encoding's name, lowercased as the standard requires.
    #[js_method(getter, enumerable)]
    fn encoding(&self) -> String {
        self.encoding.name().to_ascii_lowercase()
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
    /// Returns a `TypeError` if the input is invalid or, in fatal mode, if it is malformed.
    #[js_method]
    fn decode(&self, input: Optional<JSObject>, options: Optional<JSValue>) -> JSResult<String> {
        let stream = dictionary_flag(options.0.as_ref(), "stream")?;

        // Borrow the input's bytes: decoding runs no JavaScript, so the buffer
        // cannot change underneath. A DataView's bytes are copied out.
        let typed_array: AnyJSTypedArray;
        let array_buffer: JSArrayBuffer;
        let view_bytes: Vec<u8>;
        let input: &[u8] = match input.0 {
            None => &[],
            Some(input) => {
                if let Some(view) = AnyJSTypedArray::from_object(input.clone()) {
                    typed_array = view;
                    typed_array.as_bytes().ok_or_else(|| {
                        HostError::new(rong::error::E_INVALID_ARG, "Invalid TypedArray")
                            .with_name("TypeError")
                    })?
                } else if let Some(buffer) = JSArrayBuffer::from_object(input.clone()) {
                    array_buffer = buffer;
                    array_buffer.as_bytes()
                } else if let Some(bytes) = data_view_bytes(&input)? {
                    view_bytes = bytes;
                    &view_bytes
                } else {
                    return Err(HostError::new(
                        rong::error::E_INVALID_ARG,
                        "Input must be an ArrayBuffer or ArrayBufferView",
                    )
                    .with_name("TypeError")
                    .into());
                }
            }
        };

        let last = !stream;
        let mut slot = self.decoder.borrow_mut();
        if slot.is_none() {
            self.unread.borrow_mut().clear();
            // A whole valid UTF-8 input decodes as one copy.
            if last
                && self.encoding == encoding_rs::UTF_8
                && let Ok(text) = std::str::from_utf8(self.strip_utf8_bom(input))
            {
                return Ok(text.to_owned());
            }
        }
        let decoder = slot.get_or_insert_with(|| {
            if self.ignore_bom {
                self.encoding.new_decoder_without_bom_handling()
            } else {
                self.encoding.new_decoder_with_bom_removal()
            }
        });

        let mut unread = std::mem::take(&mut *self.unread.borrow_mut());
        let bytes = if unread.is_empty() {
            input
        } else {
            unread.extend_from_slice(input);
            unread.as_slice()
        };

        let result = if self.fatal {
            decode_fatal(decoder, bytes, last)
        } else {
            Ok(decode_replacing(decoder, bytes, last))
        };
        if last {
            *slot = None;
        }
        result.map_err(|rest| -> RongJSError {
            // A fatal error leaves a stream as it is, as the standard does:
            // the decoder keeps its state and the rest of the input stays
            // queued. Copying the rest is bounded by what each throwing call got.
            if !last {
                *self.unread.borrow_mut() = rest.to_vec();
            }
            HostError::new(
                rong::error::E_INVALID_DATA,
                format!("The encoded data was not valid {}", self.encoding.name()),
            )
            .with_name("TypeError")
            .into()
        })
    }
}

impl TextDecoder {
    fn strip_utf8_bom<'a>(&self, bytes: &'a [u8]) -> &'a [u8] {
        if self.ignore_bom {
            bytes
        } else {
            bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes)
        }
    }
}

/// Room for decoding `src`: UTF-8 input starts at its own length, since it
/// grows only by replacements; other encodings take `encoding_rs`'s bound.
fn initial_capacity(decoder: &Decoder, src: &[u8]) -> usize {
    if decoder.encoding() == encoding_rs::UTF_8 {
        src.len() + 16
    } else {
        decoder
            .max_utf8_buffer_length(src.len())
            .unwrap_or(src.len())
    }
}

fn decode_replacing(decoder: &mut Decoder, mut src: &[u8], last: bool) -> String {
    let mut text = String::with_capacity(initial_capacity(decoder, src));
    loop {
        let (result, read, _) = decoder.decode_to_string(src, &mut text, last);
        src = &src[read..];
        match result {
            CoderResult::InputEmpty => return text,
            CoderResult::OutputFull => text.reserve(src.len().max(16)),
        }
    }
}

/// Decodes without replacement; a malformed sequence is an error carrying the
/// input after it.
fn decode_fatal<'a>(
    decoder: &mut Decoder,
    mut src: &'a [u8],
    last: bool,
) -> Result<String, &'a [u8]> {
    let mut text = String::with_capacity(initial_capacity(decoder, src));
    loop {
        let (result, read) = decoder.decode_to_string_without_replacement(src, &mut text, last);
        src = &src[read..];
        match result {
            DecoderResult::InputEmpty => return Ok(text),
            DecoderResult::OutputFull => text.reserve(src.len().max(16)),
            DecoderResult::Malformed(..) => return Err(src),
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

pub(crate) fn init(ctx: &JSContext) -> JSResult<()> {
    ctx.register_class::<TextDecoder>()?;
    install_data_view_access(ctx)?;
    Ok(())
}
