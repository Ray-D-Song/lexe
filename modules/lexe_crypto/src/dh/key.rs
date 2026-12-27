// Finite-field KeyObjects use PKCS #3 algorithm parameters in PKCS #8 and
// SPKI. Keys copied to a blocking task never retain a QuickJS value.
use super::{build_diffie_hellman_group, generate_prime_internal, random_biguint_below};
use crate::key_object::{throw_code_error, value_to_bytes_with_encoding};
use crypto_bigint::{
    modular::{BoxedMontyForm, BoxedMontyParams},
    BoxedUint, Odd,
};
use crypto_primes::{is_prime, Flavor};
use der::{
    asn1::{AnyRef, BitStringRef, ObjectIdentifier, OctetStringRef, UintRef},
    Decode, Encode,
};
use lexe_utils::object::ObjectExt;
use num_bigint::BigUint;
use pkcs8::PrivateKeyInfoRef;
use rquickjs::{Ctx, Exception, Object, Value};
use spki::{AlgorithmIdentifierRef, SubjectPublicKeyInfoRef};
use zeroize::Zeroizing;

pub(crate) const OID: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.3.1");

#[derive(der::Sequence)]
struct Parameters<'a> {
    prime: UintRef<'a>,
    generator: UintRef<'a>,
    private_value_length: Option<u32>,
}

#[derive(Clone, PartialEq)]
pub struct Key {
    prime: Vec<u8>,
    generator: Vec<u8>,
    value: Zeroizing<Vec<u8>>,
}
impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DhKey")
            .field("bytes", &self.prime.len())
            .finish_non_exhaustive()
    }
}

pub(crate) enum Source {
    Group(Vec<u8>),
    Prime(Vec<u8>),
    Length(u32),
}

pub(crate) struct Spec {
    source: Source,
    generator: u32,
}

impl Spec {
    pub(crate) fn parse<'js>(ctx: &Ctx<'js>, obj: &Object<'js>) -> rquickjs::Result<Self> {
        let group = obj.get_optional::<_, String>("group")?;
        let prime = obj.get_optional::<_, Value>("prime")?;
        let length = obj.get_optional::<_, u32>("primeLength")?;
        let generator = obj.get_optional::<_, u32>("generator")?;
        let incompatible = |a: &str, b: &str| {
            throw_code_error(
                ctx,
                "TypeError",
                "ERR_INCOMPATIBLE_OPTION_PAIR",
                &format!("Option \"{a}\" cannot be used in combination with option \"{b}\""),
            )
        };
        let source = if let Some(group) = group {
            if prime.is_some() {
                return incompatible("group", "prime");
            }
            if length.is_some() {
                return incompatible("group", "primeLength");
            }
            if generator.is_some() {
                return incompatible("group", "generator");
            }
            Source::Group(
                build_diffie_hellman_group(ctx, &group.to_ascii_lowercase())?
                    .inner
                    .prime
                    .to_bytes_be(),
            )
        } else if let Some(prime) = prime {
            if length.is_some() {
                return incompatible("prime", "primeLength");
            }
            Source::Prime(value_to_bytes_with_encoding(ctx, &prime, None, "prime")?)
        } else if let Some(bits) = length {
            if !(512..=16384).contains(&bits) {
                return Err(Exception::throw_range(ctx, "Invalid DH prime length"));
            }
            Source::Length(bits)
        } else {
            return throw_code_error(
                ctx,
                "TypeError",
                "ERR_MISSING_OPTION",
                "At least one of the group, prime, or primeLength options is required",
            );
        };
        Ok(Self {
            source,
            generator: generator.unwrap_or(2),
        })
    }

    pub(crate) fn generate(&self) -> Result<Key, String> {
        let p = match &self.source {
            Source::Group(p) => p.clone(),
            Source::Prime(p) => {
                validate_prime(p)?;
                p.clone()
            },
            Source::Length(bits) => generate_prime_internal(*bits as usize, true, None, None)?,
        };
        let bound = BigUint::from_bytes_be(&p);
        let generator = BigUint::from(self.generator);
        validate_value(&bound, &generator)?;
        let secret = random_biguint_below(&(&bound - BigUint::from(3u8))) + BigUint::from(2u8);
        Ok(Key {
            prime: p,
            generator: generator.to_bytes_be(),
            value: Zeroizing::new(secret.to_bytes_be()),
        })
    }
}

fn validate_prime(p: &[u8]) -> Result<(), String> {
    if !(64..=2048).contains(&p.len())
        || p[0] == 0
        || !is_prime(Flavor::Safe, &BoxedUint::from_be_slice_vartime(p))
    {
        return Err("Invalid DH parameters".into());
    }
    Ok(())
}
fn validate_value(p: &BigUint, n: &BigUint) -> Result<(), String> {
    if n <= &BigUint::from(1u8) || n >= &(p - BigUint::from(1u8)) {
        return Err("Invalid DH key value".into());
    }
    Ok(())
}

impl Key {
    pub(crate) fn decode(params: Option<AnyRef<'_>>, raw: &[u8]) -> Result<Self, String> {
        let params: Parameters = params
            .ok_or("Missing DH parameters")?
            .decode_as::<Parameters>()
            .map_err(|e| e.to_string())?;
        let value = UintRef::from_der(raw).map_err(|e| e.to_string())?;
        let prime = params.prime.as_bytes();
        validate_prime(prime)?;
        let p = BigUint::from_bytes_be(prime);
        validate_value(&p, &BigUint::from_bytes_be(params.generator.as_bytes()))?;
        validate_value(&p, &BigUint::from_bytes_be(value.as_bytes()))?;
        Ok(Self {
            prime: prime.to_vec(),
            generator: params.generator.as_bytes().to_vec(),
            value: Zeroizing::new(value.as_bytes().to_vec()),
        })
    }

    pub(crate) fn encode(&self, private: bool) -> Result<Vec<u8>, String> {
        self.der(private).map_err(|e| e.to_string())
    }
    fn der(&self, private: bool) -> der::Result<Vec<u8>> {
        let params = Parameters {
            prime: UintRef::new(&self.prime)?,
            generator: UintRef::new(&self.generator)?,
            private_value_length: None,
        }
        .to_der()?;
        let algorithm = AlgorithmIdentifierRef {
            oid: OID,
            parameters: Some(AnyRef::from_der(&params)?),
        };
        let value = Zeroizing::new(UintRef::new(&self.value)?.to_der()?);
        if private {
            PrivateKeyInfoRef {
                algorithm,
                private_key: OctetStringRef::new(&value)?,
                public_key: None,
            }
            .to_der()
        } else {
            SubjectPublicKeyInfoRef {
                algorithm,
                subject_public_key: BitStringRef::from_bytes(&value)?,
            }
            .to_der()
        }
    }

    fn derive(&self, base: &[u8]) -> Result<Vec<u8>, String> {
        // Fixed precision for private exponents. The RustCrypto backend
        // performs the exponentiation at the full modulus width.
        let bits = (self.prime.len() * 8) as u32;
        let integer =
            |bytes: &[u8]| BoxedUint::from_be_slice(bytes, bits).map_err(|e| e.to_string());
        let modulus = Option::from(Odd::new(integer(&self.prime)?)).ok_or("Invalid DH modulus")?;
        let params = BoxedMontyParams::new(modulus);
        let shared = BoxedMontyForm::new(integer(base)?, &params)
            .pow(&integer(&self.value)?)
            .retrieve();
        let out = shared.to_be_bytes();
        let raw = &out[out.len() - self.prime.len()..];
        validate_value(
            &BigUint::from_bytes_be(&self.prime),
            &BigUint::from_bytes_be(raw),
        )?;
        Ok(raw.to_vec())
    }
    pub(crate) fn public(&self) -> Result<Self, String> {
        let value = self.derive(&self.generator)?;
        Ok(Self {
            prime: self.prime.clone(),
            generator: self.generator.clone(),
            value: Zeroizing::new(BigUint::from_bytes_be(&value).to_bytes_be()),
        })
    }
    pub(crate) fn secret(&self, public: &Key) -> Result<Vec<u8>, String> {
        if self.prime != public.prime || self.generator != public.generator {
            return Err("mismatching domain parameters".into());
        }
        self.derive(&public.value)
    }
}
