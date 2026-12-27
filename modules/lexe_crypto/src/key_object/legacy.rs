use super::KeyMaterial;
use der::{asn1::UintRef, Decode};
pub(super) use lexe_x509::pem::{decode_pem, BAD_DECRYPT};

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
