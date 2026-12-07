describe("TextEncoder", () => {
  test("should encode basic string to Uint8Array", () => {
    const encoder = new TextEncoder();
    const encoded = encoder.encode("hello");
    const expected = new Uint8Array([104, 101, 108, 108, 111]);
    expect(encoded).toEqual(expected);
  });

  test("should encode Unicode characters to Uint8Array", () => {
    const encoder = new TextEncoder();
    const encoded = encoder.encode("你好");
    const expected = new Uint8Array([228, 189, 160, 229, 165, 189]);
    expect(encoded).toEqual(expected);
  });

  test("should encode empty string to empty Uint8Array", () => {
    const encoder = new TextEncoder();
    const encoded = encoder.encode("");
    const expected = new Uint8Array([]);
    expect(encoded).toEqual(expected);
  });

  test("should encode null as the string \"null\"", () => {
    const encoder = new TextEncoder();
    expect(encoder.encode(null)).toEqual(new Uint8Array([110, 117, 108, 108]));
    expect(encoder.encode()).toEqual(new Uint8Array([]));
  });

  test("should encode each lone surrogate as one U+FFFD", () => {
    const encoder = new TextEncoder();
    expect(encoder.encode("\ud800")).toEqual(new Uint8Array([0xef, 0xbf, 0xbd]));
    expect(encoder.encode("a\udc00b")).toEqual(new Uint8Array([0x61, 0xef, 0xbf, 0xbd, 0x62]));
    expect(encoder.encode("\ud83d\ude00")).toEqual(new Uint8Array([0xf0, 0x9f, 0x98, 0x80]));
  });

  test("should count a lone surrogate as one unit read in encodeInto", () => {
    const encoder = new TextEncoder();
    const dest = new Uint8Array(5);
    const result = encoder.encodeInto("a\ud800b", dest);
    expect(result.read).toBe(3);
    expect(result.written).toBe(5);
    expect(dest).toEqual(new Uint8Array([0x61, 0xef, 0xbf, 0xbd, 0x62]));

    const pair = encoder.encodeInto("\ud83d\ude00", new Uint8Array(4));
    expect(pair.read).toBe(2);
    expect(pair.written).toBe(4);
  });

  test("should encode special characters (e.g., emoji) to Uint8Array", () => {
    const encoder = new TextEncoder();
    const encoded = encoder.encode("😊");
    const expected = new Uint8Array([240, 159, 152, 138]);
    expect(encoded).toEqual(expected);
  });
});

describe("TextDecoder", () => {
  test("should decode Uint8Array to basic string", () => {
    const decoder = new TextDecoder();
    const decoded = decoder.decode(new Uint8Array([104, 101, 108, 108, 111]));
    expect(decoded).toBe("hello");
  });

  test("should decode Uint8Array to Unicode characters", () => {
    const decoder = new TextDecoder();
    const decoded = decoder.decode(
      new Uint8Array([228, 189, 160, 229, 165, 189]),
    );
    expect(decoded).toBe("你好");
  });

  test("should decode empty Uint8Array to empty string", () => {
    const decoder = new TextDecoder();
    const decoded = decoder.decode(new Uint8Array([]));
    expect(decoded).toBe("");
  });

  test("should decode Uint8Array with special characters (e.g., emoji)", () => {
    const decoder = new TextDecoder();
    const decoded = decoder.decode(new Uint8Array([240, 159, 152, 138]));
    expect(decoded).toBe("😊");
  });

  test("should throw TypeError if input is not a Uint8Array", () => {
    const decoder = new TextDecoder();
    expect(() => decoder.decode(null)).toThrow(TypeError);
    expect(() => decoder.decode("hello")).toThrow(TypeError);
  });

  test("should treat undefined input as omitted", () => {
    // `input` is optional in the WHATWG Encoding spec: decode(undefined) === decode().
    const decoder = new TextDecoder();
    expect(decoder.decode(undefined)).toBe("");
    expect(decoder.decode()).toBe("");
  });

  test("should handle invalid UTF-8 sequences", () => {
    const decoder = new TextDecoder();
    const decoded = decoder.decode(new Uint8Array([0xc0, 0x80])); // Invalid UTF-8
    expect(decoded).toBe("\uFFFD\uFFFD"); // Replacement characters
  });

  test("should replace each maximal invalid subpart", () => {
    const decoder = new TextDecoder();
    // F0 9F 98 is a truncated 4-byte sequence: one U+FFFD; ED A0 80 is a surrogate: three.
    const bytes = new Uint8Array([0xf0, 0x9f, 0x98, 0x41, 0xed, 0xa0, 0x80, 0x42]);
    expect(decoder.decode(bytes)).toBe("\uFFFDA\uFFFD\uFFFD\uFFFDB");
  });

  test("should decode a 4-byte sequence split across two streaming calls", () => {
    const decoder = new TextDecoder();
    expect(decoder.decode(new Uint8Array([0x41, 0xf0, 0x9f]), { stream: true })).toBe("A");
    expect(decoder.decode(new Uint8Array([0x98, 0x8a, 0x42]))).toBe("😊B");
  });

  test("should decode a 4-byte sequence split across three streaming calls", () => {
    const decoder = new TextDecoder();
    expect(decoder.decode(new Uint8Array([0xf0]), { stream: true })).toBe("");
    expect(decoder.decode(new Uint8Array([0x9f, 0x98]), { stream: true })).toBe("");
    expect(decoder.decode(new Uint8Array([0x8a]), { stream: true })).toBe("😊");
    expect(decoder.decode()).toBe("");
  });

  test("should flush a dangling partial sequence as one U+FFFD", () => {
    const decoder = new TextDecoder();
    expect(decoder.decode(new Uint8Array([0x41, 0xe4, 0xbd]), { stream: true })).toBe("A");
    expect(decoder.decode()).toBe("\uFFFD");
    // The flush leaves nothing behind for the next stream.
    expect(decoder.decode(new Uint8Array([0x42]))).toBe("B");
  });

  test("should throw on invalid data in fatal mode, also when streaming", () => {
    const decoder = new TextDecoder("utf-8", { fatal: true });
    expect(decoder.fatal).toBe(true);
    expect(() => decoder.decode(new Uint8Array([0xff]))).toThrow(TypeError);
    expect(() => decoder.decode(new Uint8Array([0xff]), { stream: true })).toThrow(TypeError);

    // An incomplete tail is not an error until the stream is flushed.
    expect(decoder.decode(new Uint8Array([0xe4, 0xbd]), { stream: true })).toBe("");
    expect(() => decoder.decode()).toThrow(TypeError);
    // A thrown flush drops the held bytes: the next call starts a fresh stream.
    expect(decoder.decode(new Uint8Array([0x41]))).toBe("A");
  });

  test("should keep the stream going after a fatal error in a streaming call", () => {
    const decoder = new TextDecoder("utf-8", { fatal: true });
    expect(decoder.decode(new Uint8Array([0x41]), { stream: true })).toBe("A");
    expect(() => decoder.decode(new Uint8Array([0xff]), { stream: true })).toThrow(TypeError);
    // Still the same stream, so the BOM is no longer at its start.
    expect(decoder.decode(new Uint8Array([0xef, 0xbb, 0xbf]))).toBe("\uFEFF");

    // Bytes after the error stay queued for the next call.
    expect(() => decoder.decode(new Uint8Array([0xff, 0x42]), { stream: true })).toThrow(TypeError);
    expect(decoder.decode(new Uint8Array([0x43]))).toBe("BC");
  });

  test("should strip the BOM only at the start of a stream", () => {
    const bom = [0xef, 0xbb, 0xbf];
    const decoder = new TextDecoder();
    expect(decoder.ignoreBOM).toBe(false);
    expect(decoder.decode(new Uint8Array([...bom, 0x41]), { stream: true })).toBe("A");
    expect(decoder.decode(new Uint8Array([...bom, 0x42]))).toBe("\uFEFFB");
    // The flush reset the stream, so the next call starts a new one.
    expect(decoder.decode(new Uint8Array([...bom, 0x43]))).toBe("C");
    // A BOM split across calls is still the start of the stream.
    expect(decoder.decode(new Uint8Array([0xef, 0xbb]), { stream: true })).toBe("");
    expect(decoder.decode(new Uint8Array([0xbf, 0x44]))).toBe("D");
  });

  test("should keep the BOM when ignoreBOM is set", () => {
    const decoder = new TextDecoder("utf-8", { ignoreBOM: true });
    expect(decoder.ignoreBOM).toBe(true);
    expect(decoder.decode(new Uint8Array([0xef, 0xbb, 0xbf, 0x41]))).toBe("\uFEFFA");
  });

  test("should decode only the bytes an ArrayBufferView covers", () => {
    const bytes = new Uint8Array([0x78, 0x41, 0xc3, 0xa9, 0x78]);
    const decoder = new TextDecoder();
    expect(decoder.decode(new DataView(bytes.buffer, 1, 3))).toBe("Aé");
    expect(decoder.decode(bytes.subarray(1, 4))).toBe("Aé");
    expect(decoder.decode(new Uint16Array(bytes.buffer.slice(0, 4), 2, 1))).toBe("é");
  });

  test("should convert decode options with ToBoolean and accept null", () => {
    const decoder = new TextDecoder();
    expect(decoder.decode(new Uint8Array([0xe4]), { stream: 1 })).toBe("");
    expect(decoder.decode(new Uint8Array([0xbd, 0xa0]), { stream: "yes" })).toBe("你");
    expect(decoder.decode(new Uint8Array([0xe4]), { stream: 0 })).toBe("\uFFFD");
    expect(decoder.decode(new Uint8Array([0x41]), null)).toBe("A");
    expect(() => decoder.decode(new Uint8Array([0x41]), 1)).toThrow(TypeError);
  });

  test("should accept every UTF-8 label and reject others with RangeError", () => {
    for (const label of ["utf-8", " UTF8 ", "unicode-1-1-utf-8", "x-unicode20utf8"]) {
      expect(new TextDecoder(label).encoding).toBe("utf-8");
    }
    expect(() => new TextDecoder("")).toThrow(RangeError);
    expect(() => new TextDecoder("latin2-nonsense")).toThrow(RangeError);
  });

  test("should decode the legacy multi-byte encodings", () => {
    const decode = (label, bytes) => new TextDecoder(label).decode(new Uint8Array(bytes));
    expect(decode("gbk", [0xd6, 0xd0, 0xce, 0xc4])).toBe("中文");
    expect(decode("gb18030", [0x81, 0x30, 0x81, 0x30, 0x94, 0x39, 0xfc, 0x36])).toBe("\u0080😀");
    expect(decode("big5", [0xa4, 0xa4, 0xa4, 0xe5])).toBe("中文");
    expect(decode("shift_jis", [0x93, 0xfa, 0x96, 0x7b])).toBe("日本");
    expect(decode("euc-kr", [0xc7, 0xd1, 0xb1, 0xb9])).toBe("한국");
    expect(decode("windows-1252", [0x80, 0x41])).toBe("€A");
    expect(decode("x-user-defined", [0x80, 0x41])).toBe("\uF780A");
    expect(decode("euc-jp", [0xc6, 0xfc, 0xcb, 0xdc])).toBe("日本");
    expect(decode("iso-2022-jp", [0x1b, 0x24, 0x42, 0x46, 0x7c, 0x4b, 0x5c, 0x1b, 0x28, 0x42])).toBe("日本");
    // An invalid trail byte that is ASCII is decoded again after the U+FFFD.
    expect(decode("gbk", [0xd6, 0x7f])).toBe("\uFFFD\x7F");
  });

  test("should decode UTF-16 with its BOM and across split code units", () => {
    expect(new TextDecoder("utf-16le").decode(new Uint8Array([0xff, 0xfe, 0x41, 0x00]))).toBe("A");
    expect(new TextDecoder("utf-16be").decode(new Uint8Array([0xfe, 0xff, 0x00, 0x41]))).toBe("A");

    const decoder = new TextDecoder("utf-16le");
    expect(decoder.decode(new Uint8Array([0xff, 0xfe, 0x41]), { stream: true })).toBe("");
    expect(decoder.decode(new Uint8Array([0x00, 0x3d, 0xd8, 0x00]), { stream: true })).toBe("A");
    expect(decoder.decode(new Uint8Array([0xde]))).toBe("😀");
    // A dangling half code unit flushes as U+FFFD.
    expect(decoder.decode(new Uint8Array([0x41]))).toBe("\uFFFD");
  });

  test("should keep or ignore a UTF-16 BOM without switching byte order", () => {
    const keep = new TextDecoder("utf-16le", { ignoreBOM: true });
    expect(keep.decode(new Uint8Array([0xff, 0xfe, 0x41, 0x00]))).toBe("\uFEFFA");
    // A big-endian BOM is just U+FFFE to a little-endian decoder.
    const le = new TextDecoder("utf-16le");
    expect(le.decode(new Uint8Array([0xfe, 0xff, 0x00, 0x41]))).toBe("\uFFFE\u4100");
  });

  test("should name the encoding a label resolves to", () => {
    const names = {
      latin1: "windows-1252",
      " UTF8 ": "utf-8",
      GBK: "gbk",
      "x-gbk": "gbk",
      sjis: "shift_jis",
      "utf-16": "utf-16le",
      "UTF-16BE": "utf-16be",
      "ks_c_5601-1987": "euc-kr",
      "x-user-defined": "x-user-defined",
    };
    for (const [label, name] of Object.entries(names)) {
      expect(new TextDecoder(label).encoding).toBe(name);
    }
  });

  test("should reject the replacement encoding's labels with RangeError", () => {
    expect(() => new TextDecoder("replacement")).toThrow(RangeError);
    expect(() => new TextDecoder("iso-2022-kr")).toThrow(RangeError);
  });

  test("should throw on invalid input of a legacy encoding in fatal mode", () => {
    const decoder = new TextDecoder("gbk", { fatal: true });
    expect(() => decoder.decode(new Uint8Array([0x41, 0xff]))).toThrow(TypeError);
    expect(() => decoder.decode(new Uint8Array([0xd6]))).toThrow(TypeError);
    expect(decoder.decode(new Uint8Array([0xd6, 0xd0]))).toBe("中");
  });

  test("should continue a legacy stream after a fatal error", () => {
    const decoder = new TextDecoder("gbk", { fatal: true });
    expect(decoder.decode(new Uint8Array([0xd6]), { stream: true })).toBe("");
    expect(() => decoder.decode(new Uint8Array([0xd0, 0xff, 0x41]), { stream: true })).toThrow(TypeError);
    // The input after the malformed byte stays queued.
    expect(decoder.decode(new Uint8Array([0xce, 0xc4]))).toBe("A文");
  });

  test("should convert constructor options with ToBoolean and accept null", () => {
    const decoder = new TextDecoder("utf-8", { fatal: 1, ignoreBOM: "yes" });
    expect(decoder.fatal).toBe(true);
    expect(decoder.ignoreBOM).toBe(true);
    expect(() => decoder.decode(new Uint8Array([0xff]))).toThrow(TypeError);
    const lenient = new TextDecoder("utf-8", { fatal: 0, ignoreBOM: "" });
    expect(lenient.fatal).toBe(false);
    expect(lenient.ignoreBOM).toBe(false);
    expect(new TextDecoder("utf-8", null).fatal).toBe(false);
    expect(new TextDecoder(undefined, undefined).encoding).toBe("utf-8");
    expect(() => new TextDecoder("utf-8", true)).toThrow(TypeError);
  });
});

function thrownName(fn) {
  try {
    fn();
  } catch (e) {
    return e.name;
  }
  return "no error";
}

describe("Base64 Encoding", () => {
  test("should encode a string to base64", () => {
    expect(btoa("Hello, World!")).toBe("SGVsbG8sIFdvcmxkIQ==");
  });

  test("should decode a base64 string", () => {
    expect(atob("SGVsbG8sIFdvcmxkIQ==")).toBe("Hello, World!");
  });

  test("should handle empty strings", () => {
    expect(btoa("")).toBe("");
    expect(atob("")).toBe("");
  });

  test("should round-trip all 256 byte values as a binary string", () => {
    let binary = "";
    for (let i = 0; i < 256; i++) binary += String.fromCharCode(i);
    const encoded = btoa(binary);
    expect(encoded.slice(0, 8)).toBe("AAECAwQF");
    const decoded = atob(encoded);
    expect(decoded.length).toBe(256);
    for (let i = 0; i < 256; i++) {
      if (decoded.charCodeAt(i) !== i) {
        throw new Error(`byte ${i} decoded as ${decoded.charCodeAt(i)}`);
      }
    }
  });

  test("should encode Latin-1 code units as single bytes", () => {
    expect(btoa("é")).toBe("6Q==");
    expect(atob("6Q==")).toBe("é");
    // UTF-8 bytes stay bytes: atob never decodes them as UTF-8.
    expect(atob("5L2g")).toBe("\u00e4\u00bd\u00a0");
  });

  test("should throw InvalidCharacterError for code units above 0xFF", () => {
    expect(thrownName(() => btoa("€"))).toBe("InvalidCharacterError");
    expect(thrownName(() => btoa("你好"))).toBe("InvalidCharacterError");
    expect(thrownName(() => btoa("\ud800"))).toBe("InvalidCharacterError");
  });

  test("should accept whitespace and missing padding", () => {
    expect(atob(" SGVs\tbG8s\nIFdv\fcmxk\rIQ ")).toBe("Hello, World!");
    expect(atob("SGVsbG8sIFdvcmxkIQ")).toBe("Hello, World!");
    expect(atob("YQ")).toBe("a");
    expect(atob("YWI")).toBe("ab");
    expect(atob("YWI=")).toBe("ab");
    // Nonzero leftover bits are discarded, not rejected.
    expect(atob("YR==")).toBe("a");
    expect(atob("YQ= =")).toBe("a");
  });

  test("should throw InvalidCharacterError for malformed input", () => {
    const malformed = [
      "InvalidBase64!", "Y", "=", "YQ=", "YQ===", "abc==",
      "Y=Q=", "ab=c", "YQ==YQ==", "-_8=", "6Q\u00e9=",
    ];
    for (const bad of malformed) {
      expect(thrownName(() => atob(bad))).toBe("InvalidCharacterError");
    }
  });
});
