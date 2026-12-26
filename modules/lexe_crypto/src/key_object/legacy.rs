//! Import traditional OpenSSL private keys. This compatibility format is
//! read-only. Encrypted exports continue to use PKCS#8.
use aes::cipher::{block_padding::Pkcs7, BlockModeDecrypt, KeyIvInit};
use der::{asn1::UintRef, Decode};
use lexe_encoding::bytes_from_hex;
use md5::{Digest, Md5};
use zeroize::Zeroizing;

use super::KeyMaterial;

pub(super) const BAD_DECRYPT: &str = "error:1C800064:Provider routines::bad decrypt";

pub(super) fn decode_pem<'a>(
    bytes: &'a [u8],
    passphrase: Option<&[u8]>,
) -> Result<(&'a str, Zeroizing<Vec<u8>>), String> {
    let pem = std::str::from_utf8(bytes).map_err(|_| "Invalid PEM encoding")?;
    let mut lines = pem.lines();
    let first = lines.next().ok_or("Missing PEM header")?;
    if lines.next() != Some("Proc-Type: 4,ENCRYPTED") {
        let (label, der) =
            der::pem::decode_vec(bytes).map_err(|e| format!("Invalid PEM private key: {e}"))?;
        return Ok((label, Zeroizing::new(der)));
    }

    let password = passphrase.ok_or("Missing passphrase for encrypted private key")?;
    let (cipher, iv) = lines
        .next()
        .and_then(|line| line.strip_prefix("DEK-Info: "))
        .and_then(|info| info.split_once(','))
        .ok_or("Missing PEM cipher or IV")?;
    if lines.next() != Some("") {
        return Err("Invalid PEM headers".into());
    }
    let iv = bytes_from_hex(iv.as_bytes()).map_err(|_| "Invalid PEM IV")?;
    if iv.len() != 16 {
        return Err("Invalid AES-CBC IV".into());
    }
    let mut body = String::from(first);
    for line in lines {
        body.push('\n');
        body.push_str(line);
    }
    body.push('\n');
    let (label, ciphertext) = der::pem::decode_vec(body.as_bytes())
        .map_err(|e| format!("Invalid PEM private key: {e}"))?;
    let header = first
        .strip_prefix("-----BEGIN ")
        .and_then(|s| s.strip_suffix("-----"))
        .ok_or("Invalid PEM label")?;
    if label != header {
        return Err("Inconsistent PEM labels".into());
    }

    // Traditional PEM uses EVP_BytesToKey with the first eight IV bytes as
    // salt. Only import a key with the caller's supplied passphrase.
    let size = match cipher {
        "AES-128-CBC" => 16,
        "AES-192-CBC" => 24,
        "AES-256-CBC" => 32,
        _ => return Err("Unsupported traditional PEM cipher".into()),
    };
    let mut key = Zeroizing::new([0u8; 32]);
    for i in (0..size).step_by(16) {
        let mut digest = Md5::new();
        if i > 0 {
            digest.update(&key[i - 16..i]);
        }
        digest.update(password);
        digest.update(&iv[..8]);
        digest.finalize_into(
            (&mut key[i..i + 16])
                .try_into()
                .map_err(|_| "Invalid key size")?,
        );
    }
    macro_rules! decrypt {
        ($aes:ty) => {
            cbc::Decryptor::<$aes>::new_from_slices(&key[..size], &iv)
                .map_err(|_| "Invalid PEM parameters")?
                .decrypt_padded_vec::<Pkcs7>(&ciphertext)
                .map_err(|_| BAD_DECRYPT)?
        };
    }
    let der = match size {
        16 => decrypt!(aes::Aes128),
        24 => decrypt!(aes::Aes192),
        _ => decrypt!(aes::Aes256),
    };
    Ok((header, Zeroizing::new(der)))
}

#[derive(der::Sequence)]
struct TraditionalDsa<'a> {
    version: u8,
    p: UintRef<'a>,
    q: UintRef<'a>,
    g: UintRef<'a>,
    public: UintRef<'a>,
    private: UintRef<'a>,
}

pub(super) fn parse_dsa(bytes: &[u8]) -> Result<KeyMaterial, String> {
    let key = TraditionalDsa::from_der(bytes).map_err(|e| e.to_string())?;
    if key.version != 0 {
        return Err("Unsupported DSA key version".into());
    }
    let uint = |n: UintRef<'_>| dsa::BoxedUint::from_be_slice_vartime(n.as_bytes());
    let params = dsa::Components::from_components(uint(key.p), uint(key.q), uint(key.g))
        .map_err(|_| "Invalid DSA parameters")?;
    let public = dsa::VerifyingKey::from_components(params, uint(key.public))
        .map_err(|_| "Invalid DSA public key")?;
    let private = dsa::SigningKey::from_components(public, uint(key.private))
        .map_err(|_| "Invalid DSA private key")?;
    Ok(KeyMaterial::DsaPrivate(Box::new(private)))
}
