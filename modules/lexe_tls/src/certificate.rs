// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use rquickjs::{Ctx, Object};
use std::collections::BTreeMap;

use crate::identity::CnValue;
pub use lexe_x509::{parse_cert_der, CertObject};
use x509_parser::prelude::*;
type CertResult<T> = std::result::Result<T, String>;

pub fn parse_cert_pem(pem: &[u8]) -> CertResult<CertObject> {
    let der = crate::pem::pem_block_to_der(pem)?;
    parse_cert_der(&der)
}

pub fn cert_object_from_js<'js>(_ctx: &Ctx<'js>, obj: &Object<'js>) -> CertResult<CertObject> {
    use rquickjs::Object as JsObject;

    let subject = if let Ok(subject_obj) = obj.get::<_, JsObject>("subject") {
        dn_map_from_js(&subject_obj)?
    } else {
        BTreeMap::new()
    };

    let issuer = if let Ok(issuer_obj) = obj.get::<_, JsObject>("issuer") {
        dn_map_from_js(&issuer_obj)?
    } else {
        BTreeMap::new()
    };

    let subjectaltname = obj
        .get::<_, Option<String>>("subjectaltname")
        .map_err(|e| e.to_string())?;

    Ok(CertObject {
        subject,
        issuer,
        subjectaltname,
        valid_from: obj
            .get::<_, Option<String>>("valid_from")
            .ok()
            .flatten()
            .unwrap_or_default(),
        valid_to: obj
            .get::<_, Option<String>>("valid_to")
            .ok()
            .flatten()
            .unwrap_or_default(),
        serial_number: obj
            .get::<_, Option<String>>("serialNumber")
            .ok()
            .flatten()
            .unwrap_or_default(),
        fingerprint: obj
            .get::<_, Option<String>>("fingerprint")
            .ok()
            .flatten()
            .unwrap_or_default(),
        fingerprint256: obj
            .get::<_, Option<String>>("fingerprint256")
            .ok()
            .flatten()
            .unwrap_or_default(),
        raw: Vec::new(),
        issuer_certificate: None,
    })
}

fn dn_map_from_js(obj: &rquickjs::Object<'_>) -> CertResult<BTreeMap<String, CnValue>> {
    let mut map = BTreeMap::new();
    for key in obj.keys::<String>() {
        let key = key.map_err(|e| e.to_string())?;
        if let Ok(value) = obj.get::<_, String>(&key) {
            map.insert(key, CnValue::Single(value));
        } else if let Ok(array) = obj.get::<_, rquickjs::Array>(&key) {
            let mut values = Vec::new();
            for i in 0..array.len() {
                if let Ok(value) = array.get::<String>(i) {
                    values.push(value);
                }
            }
            match values.len() {
                0 => {},
                1 => {
                    map.insert(key, CnValue::Single(values.remove(0)));
                },
                _ => {
                    map.insert(key, CnValue::Multiple(values));
                },
            }
        }
    }
    Ok(map)
}

/// Complete a local PEM chain from the supplied CA material. Verifying
/// trust is the TLS provider's responsibility. Authority names are used
/// only to choose which public certificates to present to the peer.
pub(crate) fn append_issuers(chain: &mut Vec<Vec<u8>>, candidates: &[Vec<u8>], include_root: bool) {
    let parsed: Vec<_> = candidates
        .iter()
        .filter_map(|pem| {
            let der = crate::pem::pem_block_to_der(pem).ok()?;
            let (_, cert) = X509Certificate::from_der(&der).ok()?;
            Some((
                pem,
                cert.subject().as_raw().to_vec(),
                cert.issuer().as_raw().to_vec(),
            ))
        })
        .collect();
    while let Some(last) = chain.last() {
        let Ok(der) = crate::pem::pem_block_to_der(last) else {
            break;
        };
        let Ok((_, cert)) = X509Certificate::from_der(&der) else {
            break;
        };
        if cert.subject() == cert.issuer() {
            break;
        }
        let Some((pem, _, _)) = parsed.iter().find(|(pem, subject, issuer)| {
            subject.as_slice() == cert.issuer().as_raw()
                && (include_root || subject != issuer)
                && !chain.contains(pem)
        }) else {
            break;
        };
        chain.push((*pem).clone());
    }
}

pub fn parse_cert_chain_der(chain: &[Vec<u8>]) -> CertResult<Vec<CertObject>> {
    let mut certs = chain
        .iter()
        .map(|der| parse_cert_der(der))
        .collect::<CertResult<Vec<_>>>()?;
    if certs.is_empty() {
        return Ok(certs);
    }
    if certs.len() == 1 {
        let root = certs[0].clone();
        certs[0].issuer_certificate = Some(Box::new(root));
        return Ok(certs);
    }

    let n = certs.len();
    let root = certs[n - 1].clone();
    certs[n - 1].issuer_certificate = Some(Box::new(root));

    for i in (0..n - 1).rev() {
        let issuer = certs[i + 1].clone();
        certs[i].issuer_certificate = Some(Box::new(issuer));
    }

    Ok(certs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{check_server_identity, CnValue};
    use rquickjs::{Context, Runtime};

    #[test]
    fn parse_cert_chain_links_all_issuer_levels() {
        let leaf = crate::pem::pem_block_to_der(fixtures::CHAIN_LEAF_CERT.as_bytes()).unwrap();
        let intermediate =
            crate::pem::pem_block_to_der(fixtures::INTERMEDIATE_CERT.as_bytes()).unwrap();
        let root = crate::pem::pem_block_to_der(fixtures::ROOT_CA.as_bytes()).unwrap();

        let chain = parse_cert_chain_der(&[leaf, intermediate, root]).unwrap();
        let leaf_fp = chain[0].fingerprint256.clone();
        let intermediate_fp = chain[1].fingerprint256.clone();
        let root_fp = chain[2].fingerprint256.clone();

        let intermediate_link = chain[0].issuer_certificate.as_ref().expect("leaf issuer");
        assert_eq!(intermediate_link.fingerprint256, intermediate_fp);

        let root_link = intermediate_link
            .issuer_certificate
            .as_ref()
            .expect("intermediate issuer");
        assert_eq!(root_link.fingerprint256, root_fp);

        let root_self = root_link
            .issuer_certificate
            .as_ref()
            .expect("root self issuer");
        assert_eq!(root_self.fingerprint256, root_fp);
        assert_eq!(leaf_fp, chain[0].fingerprint256);
    }

    #[test]
    fn cert_object_from_js_ignores_corrupt_raw() {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        ctx.with(|ctx| {
            let cert = Object::new(ctx.clone()).unwrap();
            cert.set("subjectaltname", "DNS:localhost").unwrap();
            cert.set("raw", vec![0u8, 1, 2]).unwrap();
            let parsed = cert_object_from_js(&ctx, &cert).unwrap();
            assert_eq!(parsed.subjectaltname.as_deref(), Some("DNS:localhost"));
            assert!(parsed.raw.is_empty());
        });
    }

    #[test]
    fn exported_check_server_identity_uses_subject_fields() {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        ctx.with(|ctx| {
            let cert = Object::new(ctx.clone()).unwrap();
            cert.set("subjectaltname", "DNS:localhost").unwrap();
            cert.set("raw", vec![0u8, 1, 2]).unwrap();
            let parsed = cert_object_from_js(&ctx, &cert).unwrap();
            assert!(check_server_identity(&ctx, "localhost", &parsed)
                .unwrap()
                .is_none());
        });
    }

    #[test]
    fn cert_object_from_js_reads_cn_arrays() {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        ctx.with(|ctx| {
            let cert = Object::new(ctx.clone()).unwrap();
            let subject = Object::new(ctx.clone()).unwrap();
            let cn = rquickjs::Array::new(ctx.clone()).unwrap();
            cn.set(0, "a.example.com").unwrap();
            cn.set(1, "localhost").unwrap();
            subject.set("CN", cn).unwrap();
            cert.set("subject", subject).unwrap();

            let parsed = cert_object_from_js(&ctx, &cert).unwrap();
            match parsed.subject.get("CN").unwrap() {
                CnValue::Multiple(values) => {
                    assert!(values.contains(&"localhost".to_string()));
                },
                other => panic!("expected multiple CN values, got {other:?}"),
            }
            assert!(check_server_identity(&ctx, "localhost", &parsed).is_ok());
            assert!(check_server_identity(&ctx, "localhost", &parsed)
                .unwrap()
                .is_none());
        });
    }

    mod fixtures {
        pub use lexe_test_tls::fixtures::{CHAIN_LEAF_CERT, INTERMEDIATE_CERT, ROOT_CA};
    }
}
