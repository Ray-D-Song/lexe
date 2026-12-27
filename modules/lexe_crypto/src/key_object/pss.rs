//! Keep PSS-only usage and RSASSA-PSS-params attached to the key throughout
//! import, public-key derivation and export. An omitted parameter sequence
//! permits any digest. An empty sequence has the PKCS#1 defaults.
use super::OID_RSA_PSS;
use crate::{hash::HashAlgorithm, rsa::RSA_PKCS1_PSS_PADDING};
use der::{
    asn1::{AnyRef, BitStringRef, ObjectIdentifier, OctetStringRef},
    Encode,
};
use pkcs8::PrivateKeyInfoRef;
use rquickjs::Object;
use rsa::{
    pkcs1::RsaPssParams,
    sha2::{Sha256, Sha384, Sha512},
};
use sha1::Sha1;
use spki::{AlgorithmIdentifierRef, SubjectPublicKeyInfoRef};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RsaKind {
    Rsa,
    Pss,
    Restricted {
        hash: HashAlgorithm,
        mgf: HashAlgorithm,
        min_salt: u8,
    },
}

fn digest_id(hash: HashAlgorithm) -> Result<ObjectIdentifier, String> {
    use const_oid::AssociatedOid;
    Ok(match hash {
        HashAlgorithm::Sha1 => Sha1::OID,
        HashAlgorithm::Sha256 => Sha256::OID,
        HashAlgorithm::Sha384 => Sha384::OID,
        HashAlgorithm::Sha512 => Sha512::OID,
        HashAlgorithm::Md5 => return Err("Invalid PSS digest".into()),
    })
}
fn digest_from_id(id: ObjectIdentifier) -> Result<HashAlgorithm, String> {
    [
        HashAlgorithm::Sha1,
        HashAlgorithm::Sha256,
        HashAlgorithm::Sha384,
        HashAlgorithm::Sha512,
    ]
    .into_iter()
    .find(|hash| digest_id(*hash) == Ok(id))
    .ok_or_else(|| "Unsupported PSS digest".into())
}

impl RsaKind {
    pub fn is_pss(self) -> bool {
        self != Self::Rsa
    }
    pub fn parse(alg: AlgorithmIdentifierRef<'_>) -> Result<Self, String> {
        if alg.oid != OID_RSA_PSS {
            return Ok(Self::Rsa);
        }
        let Some(value) = alg.parameters else {
            return Ok(Self::Pss);
        };
        let p = value
            .decode_as::<RsaPssParams>()
            .map_err(|e| e.to_string())?;
        if p.mask_gen.oid != RsaPssParams::default().mask_gen.oid {
            return Err("Unsupported PSS mask generation function".into());
        }
        let mgf = p.mask_gen.parameters.ok_or("Missing MGF1 digest")?;
        for digest in [p.hash, mgf] {
            if digest.parameters.is_some_and(|v| v != AnyRef::NULL) {
                return Err("Invalid PSS digest parameters".into());
            }
        }
        Ok(Self::Restricted {
            hash: digest_from_id(p.hash.oid)?,
            mgf: digest_from_id(mgf.oid)?,
            min_salt: p.salt_len,
        })
    }

    pub fn generate(
        hash: Option<String>,
        mgf: Option<String>,
        salt: Option<i32>,
    ) -> Result<Self, String> {
        if hash.is_none() && mgf.is_none() && salt.is_none() {
            return Ok(Self::Pss);
        }
        let hash = HashAlgorithm::try_from(hash.as_deref().unwrap_or("sha1"))?;
        let mgf = mgf
            .as_deref()
            .map(HashAlgorithm::try_from)
            .transpose()?
            .unwrap_or(hash);
        digest_id(hash)?;
        digest_id(mgf)?;
        let min_salt = u8::try_from(salt.unwrap_or(hash.digest_len() as i32))
            .map_err(|_| "Invalid PSS salt length")?;
        Ok(Self::Restricted {
            hash,
            mgf,
            min_salt,
        })
    }

    pub fn details(self, obj: &Object<'_>) -> rquickjs::Result<()> {
        if let Self::Restricted {
            hash,
            mgf,
            min_salt,
        } = self
        {
            obj.set(
                "hashAlgorithm",
                hash.as_str().to_ascii_lowercase().replace('-', ""),
            )?;
            obj.set(
                "mgf1HashAlgorithm",
                mgf.as_str().to_ascii_lowercase().replace('-', ""),
            )?;
            obj.set("saltLength", min_salt)?;
        }
        Ok(())
    }

    pub fn validate(
        self,
        digest: HashAlgorithm,
        padding: i32,
        salt: Option<i32>,
    ) -> Result<(), String> {
        if self.is_pss() && padding != RSA_PKCS1_PSS_PADDING {
            return Err("illegal or unsupported padding mode".into());
        }
        if let Self::Restricted {
            hash,
            mgf,
            min_salt,
        } = self
        {
            if salt.is_some_and(|s| {
                s >= 0 && s < i32::from(min_salt)
                    || s == -1 && digest.digest_len() < min_salt as usize
            }) {
                return Err("pss saltlen too small".into());
            }
            if digest != hash {
                return Err("digest not allowed".into());
            }
            // This provider uses one digest for PSS and MGF1. It must not
            // silently substitute another digest for an encoded constraint.
            if mgf != hash {
                return Err("Unsupported PSS mask digest for this provider".into());
            }
        }
        Ok(())
    }
    pub fn check_salt(self, len: usize, max: usize) -> Result<(), String> {
        if len > max {
            return Err("data too large for key size".into());
        }
        if let Self::Restricted { min_salt, .. } = self {
            if len < usize::from(min_salt) {
                return Err("pss saltlen too small".into());
            }
        }
        Ok(())
    }
    pub fn encode(self, pkcs1: &[u8], private: bool) -> Result<Vec<u8>, String> {
        let params = match self {
            Self::Rsa => Some(AnyRef::NULL.to_der().map_err(|e| e.to_string())?),
            Self::Pss => None,
            Self::Restricted {
                hash,
                mgf,
                min_salt,
            } => {
                let mut p = RsaPssParams::new::<Sha1>(min_salt);
                p.hash.oid = digest_id(hash)?;
                p.mask_gen.parameters = Some(AlgorithmIdentifierRef {
                    oid: digest_id(mgf)?,
                    parameters: Some(AnyRef::NULL),
                });
                Some(p.to_der().map_err(|e| e.to_string())?)
            },
        };
        let algorithm = AlgorithmIdentifierRef {
            oid: if self.is_pss() {
                OID_RSA_PSS
            } else {
                rsa::pkcs1::ALGORITHM_OID
            },
            parameters: params
                .as_deref()
                .map(AnyRef::from_der)
                .transpose()
                .map_err(|e| e.to_string())?,
        };
        use der::Decode;
        if private {
            PrivateKeyInfoRef {
                algorithm,
                private_key: OctetStringRef::new(pkcs1).map_err(|e| e.to_string())?,
                public_key: None,
            }
            .to_der()
        } else {
            SubjectPublicKeyInfoRef {
                algorithm,
                subject_public_key: BitStringRef::from_bytes(pkcs1).map_err(|e| e.to_string())?,
            }
            .to_der()
        }
        .map_err(|e| e.to_string())
    }
}
