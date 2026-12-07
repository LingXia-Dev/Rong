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
    expect(thrownName(() => btoa("\ud800"))).not.toBe("no error");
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
