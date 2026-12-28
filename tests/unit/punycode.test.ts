import { decode, encode, toASCII, toUnicode, ucs2 } from "node:punycode";

it("round trips raw labels without applying URL normalization", () => {
  expect(require("punycode").encode).toBe(encode);
  expect(encode("Goethe")).toBe("Goethe-");
  expect(decode("Bcher-kva")).toBe("Bücher");
  expect(encode("日本語")).toBe("wgv71a119e");
  expect(toASCII("Bücher@日本語。com")).toBe("Bücher@xn--wgv71a119e.com");
  expect(toUnicode("xn--BCHER-kva\uff0ecom")).toBe("bücher.com");
  const mixed = "\ud800\ud800\udc00\udfff";
  expect(ucs2.decode(mixed)).toEqual([0xd800, 0x10000, 0xdfff]);
  expect(ucs2.encode(ucs2.decode(mixed))).toBe(mixed);
  expect(decode(encode(mixed))).toBe(mixed);
  for (const invalid of ["-", "あ", "é-", "99999999999999"]) {
    expect(() => decode(invalid)).toThrow(RangeError);
  }
});
