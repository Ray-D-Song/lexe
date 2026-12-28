import type { webcrypto } from "node:crypto";

const DECODER = new TextDecoder();
const ENCODER = new TextEncoder();
const TEST_MESSAGE = "This is test message.";
const ENCODED_DATA = ENCODER.encode(TEST_MESSAGE);

// Limited crypto providers (crypto-ring, crypto-graviola) only support digest
const LIMITED_CRYPTO = process.env.LEXE_LIMITED_CRYPTO === "1";
const fullCrypto = LIMITED_CRYPTO ? describe.skip : describe;

describe("SubtleCrypto digest", () => {
  it("snapshots the view after algorithm conversion and before returning", async () => {
    const expected = await crypto.subtle.digest("SHA-256", Uint8Array.of(7));
    const input = Uint8Array.of(1, 2, 3).subarray(1, 2);
    const promise = crypto.subtle.digest({
      get name() { input[0] = 7; return "SHA-256"; },
    }, input);
    expect(input[0]).toBe(7);
    input[0] = 9;
    expect(new Uint8Array(await promise)).toEqual(new Uint8Array(expected));
    const empty = await crypto.subtle.digest("SHA-256", new Uint8Array(0));
    const transferred = crypto.subtle.digest({
      get name() { input.buffer.transfer(); return "SHA-256"; },
    }, input);
    expect(new Uint8Array(await transferred)).toEqual(new Uint8Array(empty));
  });

  it("rejects shared input and invalid receivers through promises", async () => {
    const memory = new WebAssembly.Memory({ initial: 1, maximum: 1, shared: true });
    for (const shared of [new SharedArrayBuffer(8), memory.buffer]) {
      for (const input of [shared, new Uint8Array(shared), new DataView(shared)]) {
        await expect(crypto.subtle.digest("SHA-256", input as BufferSource)).rejects.toThrow(TypeError);
      }
    }
    const { digest } = crypto.subtle;
    await expect(digest("SHA-256", new ArrayBuffer(0))).rejects.toThrow(TypeError);
  });

  it("copies input before returning and normalizes only ASCII algorithm names", async () => {
    const bytes = new Uint8Array([1, 2]);
    const result = crypto.subtle.digest("sha-256", bytes);
    bytes.fill(0);
    const expected = await crypto.subtle.digest("SHA-256", new Uint8Array([1, 2]));
    expect(new Uint8Array(await result)).toEqual(new Uint8Array(expected));
    await expect(crypto.subtle.digest("ſHA-256", bytes)).rejects.toThrow(DOMException);
  });

  it("should calculate correctly SHA-1/256/384/512 digest", async () => {
    const parameters: [string, number[]][] = [
      [
        "SHA-1",
        [
          77, 178, 99, 24, 75, 24, 35, 67, 75, 116, 194, 145, 251, 77, 201, 158,
          163, 128, 52, 146,
        ],
      ],
      [
        "SHA-256",
        [
          25, 251, 197, 98, 46, 227, 66, 238, 69, 151, 67, 175, 68, 184, 76,
          182, 55, 172, 65, 183, 49, 68, 7, 196, 44, 100, 140, 80, 173, 34, 85,
          162,
        ],
      ],
      [
        "SHA-384",
        [
          120, 197, 163, 25, 168, 231, 230, 188, 103, 31, 71, 249, 169, 230,
          153, 177, 79, 131, 234, 88, 93, 74, 22, 71, 169, 225, 35, 40, 129,
          238, 168, 107, 148, 105, 238, 23, 160, 190, 147, 195, 162, 135, 202,
          230, 26, 130, 124, 245,
        ],
      ],
      [
        "SHA-512",
        [
          197, 205, 134, 50, 153, 136, 53, 103, 159, 209, 236, 27, 212, 147,
          229, 162, 64, 1, 116, 206, 59, 187, 12, 223, 135, 121, 147, 143, 26,
          203, 161, 238, 57, 27, 254, 202, 96, 207, 172, 168, 12, 47, 150, 164,
          182, 235, 183, 159, 134, 226, 198, 183, 61, 128, 211, 133, 33, 12,
          168, 19, 139, 120, 80, 145,
        ],
      ],
    ];
    for (const [name, digest] of parameters) {
      const result = new Uint8Array(
        await crypto.subtle.digest(name, ENCODED_DATA)
      );

      expect(result).toEqual(new Uint8Array(digest));
    }
  });
});

fullCrypto("SubtleCrypto key formats and algorithm validation", () => {
  it("round trips an Ed25519 private JWK without wrapping the seed twice", async () => {
    const { privateKey, publicKey } = (await crypto.subtle.generateKey("Ed25519", true, [
      "sign",
      "verify",
    ])) as CryptoKeyPair;
    const jwk = await crypto.subtle.exportKey("jwk", privateKey);
    expect(jwk.alg).toBe("Ed25519");
    expect(Buffer.from(jwk.d!, "base64url").length).toBe(32);
    const copy = await crypto.subtle.importKey("jwk", jwk, "Ed25519", true, ["sign"]);
    expect(await crypto.subtle.exportKey("jwk", copy)).toEqual(jwk);
    const signature = await crypto.subtle.sign("Ed25519", copy, ENCODED_DATA);
    expect(await crypto.subtle.verify("Ed25519", publicKey, signature, ENCODED_DATA)).toBe(true);
  });

  it("keeps derivation private, masks partial bytes, and validates peer keys", async () => {
    const { privateKey, publicKey } = (await crypto.subtle.generateKey("X25519", true, [
      "deriveBits",
    ])) as CryptoKeyPair;
    expect(publicKey.usages).toEqual([]);
    const pkcs8 = await crypto.subtle.exportKey("pkcs8", privateKey);
    const copy = await crypto.subtle.importKey("pkcs8", pkcs8, "X25519", true, ["deriveBits"]);
    const alg = { name: "X25519", public: publicKey };
    const bytes = new Uint8Array(await crypto.subtle.deriveBits(alg, privateKey, null));
    const partial = new Uint8Array(await crypto.subtle.deriveBits(alg, copy, 11));
    expect(partial).toEqual(Uint8Array.of(bytes[0], bytes[1] & 0xe0));
    await expect(crypto.subtle.deriveBits("X25519", copy, 16)).rejects.toThrow();
    await expect(crypto.subtle.deriveBits({ ...alg, public: copy }, copy, 16)).rejects.toThrow(DOMException);
  });

  it("authenticates AES-GCM with non-default IV and tag sizes", async () => {
    const data = Uint8Array.of(3, 4, 5);
    const key = await crypto.subtle.importKey("raw", new Uint8Array(16), "AES-GCM", false, [
      "encrypt",
      "decrypt",
    ]);
    const alg = { name: "AES-GCM", iv: new Uint8Array(16), additionalData: Uint8Array.of(1, 2, 3), tagLength: 64 };
    const encrypted = new Uint8Array(await crypto.subtle.encrypt(alg, key, data));
    expect(Buffer.from(encrypted).toString("hex")).toBe("a0b62e6e0969518f1a9f57");
    expect(new Uint8Array(await crypto.subtle.decrypt(alg, key, encrypted))).toEqual(data);
    encrypted[encrypted.length - 1] ^= 1;
    await expect(crypto.subtle.decrypt(alg, key, encrypted)).rejects.toThrow(DOMException);
    await expect(crypto.subtle.encrypt({ ...alg, name: "AES-CBC" }, key, data)).rejects.toThrow(DOMException);
  });
});

fullCrypto("SubtleCrypto generateKey/sign/verify", () => {
  // Common test parameters
  const keyLengths = [128, 192, 256];
  const hashAlgorithms = ["SHA-1", "SHA-256", "SHA-384", "SHA-512"];
  const curves = ["P-256", "P-384"];
  const rsaParams = {
    modulusLength: 1024,
    publicExponent: new Uint8Array([0x01, 0x00, 0x01]),
  };

  it("should be processing AES-CBC/AES-CTR/AES-GCM/AES-KW algorithm", async () => {
    const aesAlgorithms = ["AES-CBC", "AES-CTR", "AES-GCM"];
    const aesUsages = ["encrypt", "decrypt", "wrapKey", "unwrapKey"];
    const kwUsages = ["wrapKey", "unwrapKey"];

    const parameters = aesAlgorithms.flatMap((name) =>
      keyLengths.map((length) => ({
        name,
        length,
        usages: name === "AES-KW" ? kwUsages : aesUsages,
      }))
    );
    for (const t of parameters) {
      const algorithm = { name: t.name, length: t.length };

      const key = await crypto.subtle.generateKey(
        algorithm,
        false,
        t.usages as webcrypto.KeyUsage[]
      );

      expect(key.algorithm.name).toEqual(algorithm.name);
      expect((key.algorithm as any).length).toEqual(algorithm.length);
      expect(key.extractable).toEqual(false);
    }
  });

  it("should be processing HMAC algorithm", async () => {
    const parameters = hashAlgorithms.map((hash) => ({
      name: "HMAC",
      hash,
      usages: ["sign", "verify"],
    }));

    for (const t of parameters) {
      const algorithm = { name: t.name, hash: t.hash };

      const key = (await crypto.subtle.generateKey(
        algorithm,
        false,
        t.usages as webcrypto.KeyUsage[]
      )) as webcrypto.CryptoKey;

      expect(key.algorithm.name).toEqual(algorithm.name);
      expect((key.algorithm as any).hash).toEqual({ name: algorithm.hash });
      expect(key.extractable).toEqual(false);
    }
  });

  it("should be processing ECDH/ECDSA algorithm", async () => {
    const parameters: {
      name: string;
      namedCurve: string;
      usages: string[];
      hash?: string;
    }[] = [
      ...curves.map((curve, i) => ({
        name: "ECDSA",
        namedCurve: curve,
        usages: ["sign", "verify"],
        hash: i === 0 ? "SHA-256" : "SHA-384",
      })),
      ...curves.map((curve) => ({
        name: "ECDH",
        namedCurve: curve,
        usages: ["deriveKey", "deriveBits"],
      })),
    ];

    for (const t of parameters) {
      const algorithm = { name: t.name, namedCurve: t.namedCurve };

      const { privateKey, publicKey } = await crypto.subtle.generateKey(
        algorithm,
        true,
        t.usages as webcrypto.KeyUsage[]
      );

      const keyAlgorithm = privateKey.algorithm as any;

      expect(keyAlgorithm.name).toEqual(algorithm.name);
      expect(keyAlgorithm.namedCurve).toEqual(algorithm.namedCurve);
      expect(privateKey.extractable).toEqual(true);
      expect(publicKey.extractable).toEqual(true);

      if (t.usages.includes("sign")) {
        const signature = await crypto.subtle.sign(
          {
            name: t.name,
            hash: t.hash,
          },
          privateKey,
          ENCODED_DATA
        );
        const isValid = await crypto.subtle.verify(
          {
            name: t.name,
            hash: t.hash,
          },
          publicKey,
          signature,
          ENCODED_DATA
        );

        expect(isValid).toBeTruthy();
      }
    }
  });

  it("should be processing Ed25519 algorithm", async () => {
    const parameters = [
      {
        name: "Ed25519",
        usages: ["sign", "verify"],
      },
    ];

    for (const t of parameters) {
      const algorithm = { name: t.name };

      const { privateKey, publicKey } = (await crypto.subtle.generateKey(
        algorithm,
        true,
        t.usages as webcrypto.KeyUsage[]
      )) as webcrypto.CryptoKeyPair;

      expect(privateKey.algorithm.name).toEqual(algorithm.name);
      expect(privateKey.extractable).toEqual(true);
      expect(publicKey.extractable).toEqual(true);

      if (t.usages.includes("sign")) {
        const signature = await crypto.subtle.sign(
          { name: t.name },
          privateKey,
          ENCODED_DATA
        );
        const isValid = await crypto.subtle.verify(
          { name: t.name },
          publicKey,
          signature,
          ENCODED_DATA
        );

        expect(isValid).toBeTruthy();
      }
    }
  });

  it("should be processing RSA-PSS/RSA-OAEP/RSASSA-PKCS1-v1_5 algorithm", async () => {
    const rsaAlgorithms = [
      {
        name: "RSA-PSS",
        usages: ["sign", "verify"],
      },
      {
        name: "RSA-OAEP",
        usages: ["encrypt", "decrypt", "wrapKey", "unwrapKey"],
      },
      {
        name: "RSASSA-PKCS1-v1_5",
        usages: ["sign", "verify"],
      },
    ];

    const parameters = rsaAlgorithms.flatMap((algo) =>
      hashAlgorithms
        .filter((h) => h !== "SHA-1")
        .map((hash) => ({
          ...algo,
          ...rsaParams,
          hash,
        }))
    );

    for (const t of parameters) {
      const algorithm = {
        name: t.name,
        modulusLength: t.modulusLength,
        publicExponent: t.publicExponent,
        hash: t.hash,
      };

      const { privateKey, publicKey } = await crypto.subtle.generateKey(
        algorithm,
        true,
        t.usages as webcrypto.KeyUsage[]
      );

      const privateKeyAlgorithm = privateKey.algorithm as any;
      const publicKeyAlgorithm = publicKey.algorithm as any;

      expect(privateKey.algorithm.name).toEqual(t.name);
      expect(privateKeyAlgorithm.hash).toEqual({ name: algorithm.hash });
      expect(privateKey.extractable).toEqual(true);

      expect(publicKey.algorithm.name).toEqual(algorithm.name);
      expect(publicKeyAlgorithm.hash).toEqual({ name: algorithm.hash });
      expect(publicKey.extractable).toEqual(true);

      if (t.usages?.includes("sign")) {
        const signature = await crypto.subtle.sign(
          { name: t.name, saltLength: 32 },
          privateKey,
          ENCODED_DATA
        );
        const isValid = await crypto.subtle.verify(
          { name: t.name, saltLength: 32 },
          publicKey,
          signature,
          ENCODED_DATA
        );

        expect(isValid).toBeTruthy();
      }
    }
  }, 60000);
});

fullCrypto("SubtleCrypto generateKey/encrypt/decrypt", () => {
  // Common key lengths and usages for AES algorithms
  const keyLengths = [128, 192, 256];
  const commonUsages = ["encrypt", "decrypt", "wrapKey", "unwrapKey"];

  it("should be processing AES-CBC algorithm", async () => {
    const parameters = keyLengths.map((length) => ({
      name: "AES-CBC",
      length,
      iv: crypto.getRandomValues(new Uint8Array(16)),
      usages: commonUsages,
    }));

    for (const t of parameters) {
      const algorithm = { name: t.name, length: t.length };

      const key = await crypto.subtle.generateKey(
        algorithm,
        false,
        t.usages as webcrypto.KeyUsage[]
      );

      expect(key.algorithm.name).toEqual(algorithm.name);
      expect((key.algorithm as any).length).toEqual(algorithm.length);
      expect(key.extractable).toEqual(false);

      if (t.usages.includes("encrypt")) {
        const encryptedData = await crypto.subtle.encrypt(
          {
            name: t.name,
            iv: t.iv,
          },
          key,
          ENCODED_DATA
        );
        const decryptedData = await crypto.subtle.decrypt(
          {
            name: t.name,
            iv: t.iv,
          },
          key,
          encryptedData
        );

        const result = DECODER.decode(decryptedData);
        expect(result).toEqual(TEST_MESSAGE);
      }
    }
  });

  it("should be processing AES-CTR algorithm", async () => {
    const counterLengths = [32, 64, 128];
    const parameters = keyLengths.flatMap((length) =>
      counterLengths.map((counterLength) => ({
        name: "AES-CTR",
        length,
        counter: crypto.getRandomValues(new Uint8Array(16)),
        counterLength,
        usages: commonUsages,
      }))
    );

    for (const t of parameters) {
      const algorithm = { name: t.name, length: t.length };

      const key = await crypto.subtle.generateKey(
        algorithm,
        false,
        t.usages as webcrypto.KeyUsage[]
      );

      const keyAlgorithm = key.algorithm as any;

      expect(key.algorithm.name).toEqual(algorithm.name);
      expect(keyAlgorithm.length).toEqual(algorithm.length);
      expect(key.extractable).toEqual(false);

      if (t.usages.includes("encrypt")) {
        const encryptedData = await crypto.subtle.encrypt(
          {
            name: t.name,
            counter: t.counter,
            length: t.counterLength,
          },
          key,
          ENCODED_DATA
        );
        const decryptedData = await crypto.subtle.decrypt(
          {
            name: t.name,
            counter: t.counter,
            length: t.counterLength,
          },
          key,
          encryptedData
        );

        const result = DECODER.decode(decryptedData);
        expect(result).toEqual(TEST_MESSAGE);
      }
    }
  });

  it("should be processing AES-GCM algorithm", async () => {
    const parameters = keyLengths.map((length) => ({
      name: "AES-GCM",
      length,
      iv: crypto.getRandomValues(new Uint8Array(12)),
      usages: commonUsages,
    }));

    for (const t of parameters) {
      const algorithm = { name: t.name, length: t.length };

      const key = await crypto.subtle.generateKey(
        algorithm,
        false,
        t.usages as webcrypto.KeyUsage[]
      );

      const keyAlgorithm = key.algorithm as any;

      expect(key.algorithm.name).toEqual(algorithm.name);
      expect(keyAlgorithm.length).toEqual(algorithm.length);
      expect(key.extractable).toEqual(false);

      if (t.usages.includes("encrypt")) {
        const encryptedData = await crypto.subtle.encrypt(
          {
            name: t.name,
            iv: t.iv,
          },
          key,
          ENCODED_DATA
        );
        const decryptedData = await crypto.subtle.decrypt(
          {
            name: t.name,
            iv: t.iv,
          },
          key,
          encryptedData
        );

        const result = DECODER.decode(decryptedData);
        expect(result).toEqual(TEST_MESSAGE);
      }
    }
  });

  // Caveat: The current RSA implementation is too slow to complete the test within the time limit.
  it("should be processing RSA-OAEP algorithm", async () => {
    const hashAlgorithms = ["SHA-256", "SHA-384", "SHA-512"];
    const parameters = hashAlgorithms.map((hash) => ({
      name: "RSA-OAEP",
      modulusLength: 2048,
      publicExponent: new Uint8Array([1, 0, 1]),
      hash,
      usages: commonUsages,
    }));

    for (const t of parameters) {
      const algorithm = {
        name: t.name,
        modulusLength: t.modulusLength,
        publicExponent: t.publicExponent,
        hash: t.hash,
      };

      const { privateKey, publicKey } = (await crypto.subtle.generateKey(
        algorithm,
        true,
        t.usages as webcrypto.KeyUsage[]
      )) as unknown as webcrypto.CryptoKeyPair;

      const privateKeyAlgorithm = privateKey.algorithm as any;
      const publicKeyAlgorithm = publicKey.algorithm as any;

      expect(privateKey.algorithm.name).toEqual(t.name);
      expect(privateKeyAlgorithm.hash).toEqual({ name: algorithm.hash });
      expect(privateKey.extractable).toEqual(true);

      expect(publicKey.algorithm.name).toEqual(algorithm.name);
      expect(publicKeyAlgorithm.hash).toEqual({ name: algorithm.hash });
      expect(publicKey.extractable).toEqual(true);

      if (t.usages.includes("encrypt")) {
        const encryptedData = await crypto.subtle.encrypt(
          {
            name: t.name,
          },
          publicKey,
          ENCODED_DATA
        );
        const decryptedData = await crypto.subtle.decrypt(
          {
            name: t.name,
          },
          privateKey,
          encryptedData
        );

        const result = DECODER.decode(decryptedData);
        expect(result).toEqual(TEST_MESSAGE);
      }
    }
  }, 60000);
});

fullCrypto("SubtleCrypto deriveBits/deriveKey", () => {
  it("uses default HMAC lengths and keeps derived KDF keys non-extractable", async () => {
    const subtle = crypto.subtle;
    const { privateKey, publicKey } = await subtle.generateKey(
      { name: "ECDH", namedCurve: "P-521" }, false, ["deriveKey"]
    ) as webcrypto.CryptoKeyPair;
    const agreement = { name: "ECDH", public: publicKey };
    for (const algorithm of ["HKDF", { name: "PBKDF2" }]) {
      const key = await subtle.deriveKey(agreement, privateKey, algorithm, false, ["deriveBits"]);
      expect(key.extractable).toBe(false);
      expect(key.type).toBe("secret");
      expect(key.usages).toEqual(["deriveBits"]);
      await expect(subtle.exportKey("raw", key)).rejects.toMatchObject({ name: "InvalidAccessException" });
      await expect(subtle.deriveKey(agreement, privateKey, algorithm, true, ["deriveKey"]))
        .rejects.toMatchObject({ name: "SyntaxError" });
      await expect(subtle.importKey("raw", new Uint8Array(32), algorithm, true, ["deriveBits"]))
        .rejects.toMatchObject({ name: "SyntaxError" });
    }
    const hmac = { name: "HMAC", hash: "SHA-256" };
    const key = await subtle.deriveKey(agreement, privateKey, hmac, false, ["sign"]);
    expect((key.algorithm as webcrypto.HmacKeyAlgorithm).length).toBe(512);
    for (const [length, name] of [[0, "DataError"], [129, "NotSupportedError"]] as const) {
      await expect(subtle.deriveKey(agreement, privateKey, { ...hmac, length }, false, ["sign"]))
        .rejects.toMatchObject({ name });
    }
  });

  it("should be processing ECDH algorithm", async () => {
    const keyLengths = [128, 192, 256];
    const algorithms = ["AES-CBC", "AES-CTR", "AES-GCM"];

    const namedCurves = ["P-256", "P-384"];

    const derivedParams = algorithms.flatMap((name) =>
      keyLengths.map((length) => ({
        name,
        length,
      }))
    );

    for (const namedCurve of namedCurves) {
      // 1. Generate Alice's key pair
      const aliceKeyPair = await crypto.subtle.generateKey(
        {
          name: "ECDH",
          namedCurve,
        },
        true, // whether the key is extractable (i.e. can be used in exportKey)
        ["deriveKey", "deriveBits"] // can be any combination of "deriveKey" and "deriveBits"
      );

      // 2. Generate Bob's key pair
      const bobKeyPair = await crypto.subtle.generateKey(
        {
          name: "ECDH",
          namedCurve,
        },
        true,
        ["deriveKey", "deriveBits"]
      );

      for (const derived of derivedParams) {
        // 4. Alice derives a shared key using Bob's public key
        const aliceDerivedKey = await crypto.subtle.deriveKey(
          {
            name: "ECDH",
            public: bobKeyPair.publicKey,
          },
          aliceKeyPair.privateKey,
          derived,
          true, // The derived key is extractable
          ["encrypt", "decrypt"] // You can specify operations that the derived key will be used for
        );

        const bobDerivedKey = await crypto.subtle.deriveKey(
          {
            name: "ECDH",
            // public: aliceImportKey,
            public: aliceKeyPair.publicKey,
          },
          bobKeyPair.privateKey,
          derived,
          true, // The derived key is extractable
          ["encrypt", "decrypt"] // You can specify operations that the derived key will be used for
        );

        // To verify if both Alice and Bob have the same derived key, you can compare them
        const aliceKeyBuffer = new Uint8Array(
          await crypto.subtle.exportKey("raw", aliceDerivedKey)
        );
        const bobKeyBuffer = new Uint8Array(
          await crypto.subtle.exportKey("raw", bobDerivedKey)
        );

        // Compare the raw key buffers to check if the derived keys are equal
        expect(aliceKeyBuffer).toEqual(bobKeyBuffer);
      }
    }
  });

  it("should be processing HKDF algorithm", async () => {
    const hkdfSalt = new Uint8Array(16); // Salt value (can be random, but here it's set to all zeros)
    const hkdfInfo = new TextEncoder().encode("HKDF info"); // Info parameter, can be any label string

    const keyLengths = [128, 192, 256];
    const algorithms = ["AES-CBC", "AES-CTR", "AES-GCM"];
    const hashAlgorithms = ["SHA-1", "SHA-256", "SHA-384", "SHA-512"];

    const generatedParams = hashAlgorithms.map((hash) => ({
      name: "HKDF",
      salt: hkdfSalt,
      info: hkdfInfo,
      hash,
    }));

    const derivedParams = algorithms.flatMap((name) =>
      keyLengths.map((length) => ({
        name,
        length,
      }))
    );

    // 1. Generate Alice's key pair
    const aliceKeyPair = await crypto.subtle.generateKey(
      {
        name: "ECDH",
        namedCurve: "P-256",
      },
      true, // whether the key is extractable (i.e. can be used in exportKey)
      ["deriveKey", "deriveBits"] // can be any combination of "deriveKey" and "deriveBits"
    );

    // 2. Generate Bob's key pair
    const bobKeyPair = await crypto.subtle.generateKey(
      {
        name: "ECDH",
        namedCurve: "P-256",
      },
      true,
      ["deriveKey", "deriveBits"]
    );

    for (const generated of generatedParams) {
      for (const derived of derivedParams) {
        // 4. Alice derives a shared secret using Bob's public key
        const aliceSharedSecret = await crypto.subtle.deriveBits(
          {
            name: "ECDH",
            public: bobKeyPair.publicKey,
          },
          aliceKeyPair.privateKey,
          256 // number of bits to derive
        );

        // 5. Convert Alice's derived secret to a key using HKDF
        const aliceImportedKey = await crypto.subtle.importKey(
          "raw",
          aliceSharedSecret,
          "HKDF",
          false,
          ["deriveKey"]
        );

        const aliceDerivedKey = await crypto.subtle.deriveKey(
          generated,
          aliceImportedKey,
          derived,
          true,
          ["encrypt", "decrypt"]
        );

        const bobSharedSecret = await crypto.subtle.deriveBits(
          {
            name: "ECDH",
            public: aliceKeyPair.publicKey,
          },
          bobKeyPair.privateKey,
          256
        );

        // 8. Convert Bob's derived secret to a key using HKDF
        const bobImportedKey = await crypto.subtle.importKey(
          "raw",
          bobSharedSecret,
          "HKDF",
          false,
          ["deriveKey"]
        );

        const bobDerivedKey = await crypto.subtle.deriveKey(
          generated,
          bobImportedKey,
          derived,
          true,
          ["encrypt", "decrypt"]
        );

        // 9. Verify if both derived keys are the same
        const aliceKeyBuffer = new Uint8Array(
          await crypto.subtle.exportKey("raw", aliceDerivedKey)
        );
        const bobKeyBuffer = new Uint8Array(
          await crypto.subtle.exportKey("raw", bobDerivedKey)
        );

        // Compare the raw key buffers to check if the derived keys are equal
        expect(aliceKeyBuffer).toEqual(bobKeyBuffer);
      }
    }
  });

  it("should be processing PBKDF2 algorithm", async () => {
    const pbkdf2Salt = new Uint8Array(16); // Salt value (can be random, but here it's set to all zeros)
    const pbkdf2Iterations = 50; // Number of iterations for PBKDF2

    const hashAlgorithms = ["SHA-1", "SHA-256", "SHA-384", "SHA-512"];
    const generatedParams = hashAlgorithms.map((hash) => ({
      name: "PBKDF2",
      salt: pbkdf2Salt,
      iterations: pbkdf2Iterations,
      hash,
    }));

    const algorithms = ["AES-CBC", "AES-CTR", "AES-GCM"];
    const keyLengths = [128, 192, 256];
    const derivedParams = algorithms.flatMap((name) =>
      keyLengths.map((length) => ({
        name,
        length,
      }))
    );
    //.filter(({ name, length }) => !(name === "AES-GCM" && length > 128)); // Only include AES-GCM-128
    // 1. Generate Alice's key pair
    const aliceKeyPair = await crypto.subtle.generateKey(
      {
        name: "ECDH",
        namedCurve: "P-256",
      },
      true, // whether the key is extractable (i.e. can be used in exportKey)
      ["deriveKey", "deriveBits"] // can be any combination of "deriveKey" and "deriveBits"
    );

    // 2. Generate Bob's key pair
    const bobKeyPair = await crypto.subtle.generateKey(
      {
        name: "ECDH",
        namedCurve: "P-256",
      },
      true,
      ["deriveKey", "deriveBits"]
    );

    for (const generated of generatedParams) {
      for (const derived of derivedParams) {
        // 4. Alice derives a shared secret using Bob's public key

        const aliceSharedSecret = await crypto.subtle.deriveBits(
          {
            name: "ECDH",
            // public: bobImportKey,
            public: bobKeyPair.publicKey,
          },
          aliceKeyPair.privateKey,
          256 // number of bits to derive
        );

        // Use PBKDF2 to generate a derived key from Alice's shared secret
        const aliceFinalKey = await crypto.subtle.importKey(
          "raw",
          aliceSharedSecret,
          "PBKDF2",
          false,
          ["deriveKey"]
        );

        const aliceDerivedKey = await crypto.subtle.deriveKey(
          generated,
          aliceFinalKey,
          derived,
          true,
          ["encrypt", "decrypt"]
        );

        const bobSharedSecret = await crypto.subtle.deriveBits(
          {
            name: "ECDH",
            public: aliceKeyPair.publicKey,
          },
          bobKeyPair.privateKey,
          256
        );

        // 8. Convert Bob's derived secret to a key using PBKDF2
        const bobFinalKey = await crypto.subtle.importKey(
          "raw",
          bobSharedSecret,
          "PBKDF2",
          false,
          ["deriveKey"]
        );

        const bobDerivedKey = await crypto.subtle.deriveKey(
          generated,
          bobFinalKey,
          derived,
          true,
          ["encrypt", "decrypt"]
        );

        // 9. Verify if both derived keys are the same
        const aliceKeyBuffer = new Uint8Array(
          await crypto.subtle.exportKey("raw", aliceDerivedKey)
        );
        const bobKeyBuffer = new Uint8Array(
          await crypto.subtle.exportKey("raw", bobDerivedKey)
        );

        // Compare the raw key buffers to check if the derived keys are equal
        expect(aliceKeyBuffer).toEqual(bobKeyBuffer);
      }
    }
  });
});

fullCrypto("SubtileCrypto import/export", () => {
  it("should export and import keys", async () => {
    // Test different key algorithms and formats
    // Define reusable constants
    const SYMMETRIC_FORMATS: webcrypto.KeyFormat[] = ["raw", "jwk"];
    const ASYMMETRIC_FORMATS: webcrypto.KeyFormat[] = ["pkcs8", "spki", "jwk"];
    const HASH_ALGORITHMS = ["SHA-1", "SHA-256", "SHA-384", "SHA-512"];
    const EC_CURVES = ["P-256", "P-384", "P-521"];
    const AES_LENGTHS = [128, 192, 256];

    const algorithms = [
      // AES algorithms
      ...["AES-CBC", "AES-GCM", "AES-CTR"].flatMap((name) =>
        AES_LENGTHS.map((length) => ({
          generateParams: {
            name,
            length,
          },
          usages: ["encrypt", "decrypt"],
          formats: SYMMETRIC_FORMATS,
        }))
      ),

      // RSA algorithms
      ...["RSASSA-PKCS1-v1_5", "RSA-PSS", "RSA-OAEP"].flatMap((name) =>
        HASH_ALGORITHMS.map((hash) => ({
          generateParams: {
            name,
            modulusLength: 2048,
            publicExponent: new Uint8Array([1, 0, 1]),
            hash,
          },
          usages:
            name === "RSA-OAEP" ? ["encrypt", "decrypt"] : ["sign", "verify"],
          formats: ASYMMETRIC_FORMATS,
        }))
      ),

      // EC algorithms
      ...["ECDSA", "ECDH"].flatMap((name) =>
        EC_CURVES.map((namedCurve) => ({
          generateParams: {
            name,
            namedCurve,
          },
          usages:
            name === "ECDH" ? ["deriveKey", "deriveBits"] : ["sign", "verify"],
          formats: ASYMMETRIC_FORMATS,
        }))
      ),

      // HMAC
      ...HASH_ALGORITHMS.map((hash) => ({
        generateParams: {
          name: "HMAC",
          hash,
        },
        usages: ["sign", "verify"],
        formats: SYMMETRIC_FORMATS,
      })),
    ];
    for (const algorithm of algorithms) {
      // Generate key
      const key = (await crypto.subtle.generateKey(
        algorithm.generateParams,
        true,
        algorithm.usages as webcrypto.KeyUsage[]
      )) as webcrypto.CryptoKeyPair & webcrypto.CryptoKey;

      // For asymmetric keys, test both public and private keys
      const keys = algorithm.formats.includes("spki")
        ? [key.publicKey, key.privateKey]
        : [key];

      for (const k of keys) {
        for (const format of algorithm.formats) {
          if (k.type == "public" && format == "pkcs8") {
            return;
          }
          if (k.type == "private" && format == "spki") {
            return;
          }
          // Export key
          const exported = (await crypto.subtle.exportKey(
            format as any,
            k
          )) as any;

          // Import key back
          const imported = await crypto.subtle.importKey(
            format as any,
            exported,
            algorithm.generateParams,
            true,
            algorithm.usages as webcrypto.KeyUsage[]
          );

          // Export both keys again to compare
          const exportedOriginal = (await crypto.subtle.exportKey(
            format as any,
            k
          )) as any;
          const exportedImported = (await crypto.subtle.exportKey(
            format as any,
            imported
          )) as any;

          // Compare the exported keys
          if (format === "jwk") {
            expect(exportedImported).toEqual(exportedOriginal);
          } else {
            const originalBuffer = new Uint8Array(exportedOriginal);
            const importedBuffer = new Uint8Array(exportedImported);
            expect(importedBuffer).toEqual(originalBuffer);
          }
        }
      }
    }
  }, 30000);
});

fullCrypto("SubtileCrypto wrap/unwrap", () => {
  it("should wrap and unwrap keys for all supported algorithms", async () => {
    // Test parameters
    const HASH_ALGORITHMS = ["SHA-1", "SHA-256", "SHA-384", "SHA-512"];
    const AES_LENGTHS = [128, 192, 256];
    const EC_CURVES = ["P-256", "P-384", "P-521"];

    // Wrapping algorithms
    const wrappingAlgorithms = [
      // AES-KW
      ...AES_LENGTHS.map((length) => ({
        name: "AES-KW",
        generateParams: {
          name: "AES-KW",
          length,
        },
        wrapParams: {
          name: "AES-KW",
        },
        usages: ["wrapKey", "unwrapKey"],
      })),

      // RSA-OAEP
      // ...HASH_ALGORITHMS.slice(1).map((hash) => ({
      //   name: "RSA-OAEP",
      //   generateParams: {
      //     name: "RSA-OAEP",
      //     modulusLength: 4096,
      //     publicExponent: new Uint8Array([1, 0, 1]),
      //     hash,
      //   },
      //   wrapParams: {
      //     name: "RSA-OAEP",
      //   },
      //   usages: ["wrapKey", "unwrapKey"],
      // })),
    ];

    // Keys to be wrapped
    const keysToWrap = [
      // AES keys
      ...["AES-CBC", "AES-GCM", "AES-CTR"].flatMap((name) =>
        AES_LENGTHS.map((length) => ({
          generateParams: {
            name,
            length,
          },
          usages: ["encrypt", "decrypt"],
        }))
      ),

      // HMAC keys
      ...HASH_ALGORITHMS.map((hash) => ({
        generateParams: {
          name: "HMAC",
          hash,
        },
        usages: ["sign", "verify"],
      })),

      // EC keys
      ...["ECDSA", "ECDH"].flatMap((name) =>
        EC_CURVES.map((namedCurve) => ({
          generateParams: {
            name,
            namedCurve,
          },
          usages:
            name === "ECDH" ? ["deriveKey", "deriveBits"] : ["sign", "verify"],
        }))
      ),
    ];

    for (const wrappingAlg of wrappingAlgorithms) {
      // Generate wrapping key pair for RSA-OAEP or single key for AES-KW
      const wrappingKey = (await crypto.subtle.generateKey(
        wrappingAlg.generateParams,
        true,
        wrappingAlg.usages as webcrypto.KeyUsage[]
      )) as webcrypto.CryptoKeyPair & webcrypto.CryptoKey;

      for (const keyToWrap of keysToWrap) {
        // Generate key to be wrapped
        const originalKey = (await crypto.subtle.generateKey(
          keyToWrap.generateParams,
          true,
          keyToWrap.usages as webcrypto.KeyUsage[]
        )) as webcrypto.CryptoKeyPair & webcrypto.CryptoKey;

        // For asymmetric keys, test both public and private keys
        const keysToTest = originalKey.publicKey
          ? [originalKey.publicKey, originalKey.privateKey]
          : [originalKey];
        const usages = keysToTest.map((key) => key.usages);

        for (const [i, keyToTest] of keysToTest.entries()) {
          const wrappedKey = await crypto.subtle.wrapKey(
            "jwk",
            keyToTest,
            wrappingAlg.name === "RSA-OAEP"
              ? wrappingKey.publicKey
              : wrappingKey,
            wrappingAlg.wrapParams
          );

          // Unwrap the key
          const unwrappedKey = await crypto.subtle.unwrapKey(
            "jwk",
            wrappedKey,
            wrappingAlg.name === "RSA-OAEP"
              ? wrappingKey.privateKey
              : wrappingKey,
            wrappingAlg.wrapParams,
            keyToWrap.generateParams,
            true,
            usages[i]
          );

          // Export both keys to compare
          const originalExported = await crypto.subtle.exportKey(
            "jwk",
            keyToTest
          );
          const unwrappedExported = await crypto.subtle.exportKey(
            "jwk",
            unwrappedKey
          );

          expect(originalExported).toEqual(unwrappedExported);
        }
      }
    }
  }, 30000);

  it("supports WebCrypto Ed448 sign/verify and import/export", async () => {
    const kp = (await crypto.subtle.generateKey("Ed448", true, [
      "sign",
      "verify",
    ])) as webcrypto.CryptoKeyPair;
    const msg = new TextEncoder().encode("webcrypto ed448");
    const sig = await crypto.subtle.sign("Ed448", kp.privateKey, msg);
    expect(sig.byteLength).toBe(114);
    expect(await crypto.subtle.verify("Ed448", kp.publicKey, sig, msg)).toBe(true);

    const jwkPriv = await crypto.subtle.exportKey("jwk", kp.privateKey);
    expect(jwkPriv.crv).toBe("Ed448");
    const reimported = await crypto.subtle.importKey("jwk", jwkPriv, "Ed448", true, ["sign"]);
    const sig2 = await crypto.subtle.sign("Ed448", reimported, msg);
    expect(await crypto.subtle.verify("Ed448", kp.publicKey, sig2, msg)).toBe(true);
  });

  it("supports WebCrypto X448 deriveBits/deriveKey and null/fractional ECDH bit lengths", async () => {
    const a = (await crypto.subtle.generateKey("X448", true, [
      "deriveBits",
      "deriveKey",
    ])) as webcrypto.CryptoKeyPair;
    const b = (await crypto.subtle.generateKey("X448", true, [
      "deriveBits",
    ])) as webcrypto.CryptoKeyPair;
    const s1 = await crypto.subtle.deriveBits(
      { name: "X448", public: b.publicKey } as any,
      a.privateKey,
      null as any
    );
    const s2 = await crypto.subtle.deriveBits(
      { name: "X448", public: a.publicKey } as any,
      b.privateKey,
      448
    );
    expect(s1.byteLength).toBe(56);
    expect(Buffer.from(s1).equals(Buffer.from(s2))).toBe(true);

    // ECDH null & non-8-multiple length WPT semantics
    const ec = await crypto.subtle.generateKey(
      { name: "ECDH", namedCurve: "P-256" },
      false,
      ["deriveBits"]
    );
    const ecNull = await crypto.subtle.deriveBits(
      { name: "ECDH", public: ec.publicKey },
      ec.privateKey,
      null as any
    );
    const ec13 = await crypto.subtle.deriveBits(
      { name: "ECDH", public: ec.publicKey },
      ec.privateKey,
      13
    );
    expect(ecNull.byteLength).toBe(32);
    expect(ec13.byteLength).toBe(2);
    await expect(
      crypto.subtle.deriveBits({ name: "ECDH", public: ec.publicKey }, ec.privateKey, 300)
    ).rejects.toThrow();
  });

  it("supports WebCrypto Argon2id/Argon2i/Argon2d and ChaCha20-Poly1305", async () => {
    const base = await crypto.subtle.importKey(
      "raw",
      new TextEncoder().encode("password"),
      "Argon2id" as any,
      false,
      ["deriveBits", "deriveKey"]
    );
    const bits = await crypto.subtle.deriveBits(
      {
        name: "Argon2id",
        nonce: new TextEncoder().encode("somesalt"),
        parallelization: 1,
        memory: 64,
        passes: 2,
      } as any,
      base,
      256
    );
    expect(bits.byteLength).toBe(32);

    const aesFromArgon = await crypto.subtle.deriveKey(
      {
        name: "Argon2id",
        nonce: new TextEncoder().encode("somesalt"),
        parallelization: 1,
        memory: 64,
        passes: 2,
      } as any,
      base,
      { name: "AES-GCM", length: 256 },
      true,
      ["encrypt", "decrypt"]
    );
    expect((aesFromArgon.algorithm as any).length).toBe(256);

    const chachaKey = await crypto.subtle.generateKey("ChaCha20-Poly1305" as any, true, [
      "encrypt",
      "decrypt",
    ]);
    const iv = new Uint8Array(12).fill(7);
    const aad = new TextEncoder().encode("hdr");
    const pt = new TextEncoder().encode("webcrypto chacha20");
    const ct = await crypto.subtle.encrypt(
      { name: "ChaCha20-Poly1305", iv, additionalData: aad } as any,
      chachaKey as webcrypto.CryptoKey,
      pt
    );
    const dec = await crypto.subtle.decrypt(
      { name: "ChaCha20-Poly1305", iv, additionalData: aad } as any,
      chachaKey as webcrypto.CryptoKey,
      ct
    );
    expect(new TextDecoder().decode(dec)).toBe("webcrypto chacha20");
  });
});
