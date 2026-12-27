//! Read-only SPKAC support. Only the signature on this legacy request is
//! checked here. TLS and X.509 verification use their own provider policies.
use const_oid::{db::rfc5912, ObjectIdentifier};
use der::{
    asn1::{BitStringRef, Ia5StringRef},
    Decode, Encode,
};
use lexe_buffer::Buffer;
use lexe_utils::bytes::ObjectBytes;
use rquickjs::{Ctx, IntoJs, Result, Value};
use rsa::{
    pkcs8::DecodePublicKey,
    sha2::{Digest, Sha256, Sha384, Sha512},
    Pkcs1v15Sign, RsaPublicKey,
};
use spki::{AlgorithmIdentifierRef, SubjectPublicKeyInfoRef};

#[derive(der::Sequence)]
struct PublicKeyAndChallenge<'a> {
    key: SubjectPublicKeyInfoRef<'a>,
    challenge: Ia5StringRef<'a>,
}
#[derive(der::Sequence)]
struct SignedRequest<'a> {
    request: PublicKeyAndChallenge<'a>,
    algorithm: AlgorithmIdentifierRef<'a>,
    signature: BitStringRef<'a>,
}

fn verify(signed: &SignedRequest<'_>, key: &RsaPublicKey) -> bool {
    let Some(signature) = signed.signature.as_bytes() else {
        return false;
    };
    let Ok(data) = signed.request.to_der() else {
        return false;
    };
    macro_rules! verify {
        ($digest:ty) => {
            key.verify(
                Pkcs1v15Sign::new::<$digest>(),
                &<$digest>::digest(&data),
                signature,
            )
            .is_ok()
        };
    }
    const MD5_WITH_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.4");
    match signed.algorithm.oid {
        MD5_WITH_RSA => verify!(md5::Md5),
        rfc5912::SHA_1_WITH_RSA_ENCRYPTION => verify!(sha1::Sha1),
        rfc5912::SHA_256_WITH_RSA_ENCRYPTION => verify!(Sha256),
        rfc5912::SHA_384_WITH_RSA_ENCRYPTION => verify!(Sha384),
        rfc5912::SHA_512_WITH_RSA_ENCRYPTION => verify!(Sha512),
        _ => false,
    }
}

pub(crate) fn inspect<'js>(
    ctx: Ctx<'js>,
    method: String,
    bytes: ObjectBytes<'js>,
) -> Result<Value<'js>> {
    let invalid = || {
        if method == "verifySpkac" {
            false.into_js(&ctx)
        } else {
            "".into_js(&ctx)
        }
    };
    let input = bytes.as_bytes(&ctx)?;
    if input.len() > i32::MAX as usize {
        return crate::key_object::throw_code_error(
            &ctx,
            "RangeError",
            "ERR_OUT_OF_RANGE",
            "SPKAC input is too long",
        );
    }
    let Ok(data) = lexe_encoding::bytes_from_b64(input.trim_ascii()) else {
        return invalid();
    };
    let Ok(signed) = SignedRequest::from_der(&data) else {
        return invalid();
    };
    let Ok(spki) = signed.request.key.to_der() else {
        return invalid();
    };
    let Ok(key) = RsaPublicKey::from_public_key_der(&spki) else {
        return invalid();
    };
    match method.as_str() {
        "verifySpkac" => verify(&signed, &key).into_js(&ctx),
        "exportChallenge" => Buffer(signed.request.challenge.as_bytes().to_vec()).into_js(&ctx),
        "exportPublicKey" => match crate::key_object::encode_pem("PUBLIC KEY", &spki) {
            Ok(text) => Buffer(text.into_bytes()).into_js(&ctx),
            Err(_) => invalid(),
        },
        _ => invalid(),
    }
}
