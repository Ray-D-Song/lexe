// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
pub mod pem;
use std::collections::BTreeMap;

use rquickjs::{Ctx, IntoJs, Object, Result};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use x509_parser::prelude::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CnValue {
    Single(String),
    Multiple(Vec<String>),
}

impl std::fmt::Display for CnValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Single(s) => write!(f, "{s}"),
            Self::Multiple(list) => write!(f, "{list:?}"),
        }
    }
}

type CertResult<T> = std::result::Result<T, String>;

/// Node-style certificate object (Rust representation).
#[derive(Debug, Clone)]
pub struct CertObject {
    pub subject: BTreeMap<String, CnValue>,
    pub issuer: BTreeMap<String, CnValue>,
    pub subjectaltname: Option<String>,
    pub valid_from: String,
    pub valid_to: String,
    pub serial_number: String,
    pub fingerprint: String,
    pub fingerprint256: String,
    pub raw: Vec<u8>,
    pub issuer_certificate: Option<Box<CertObject>>,
}

impl CertObject {
    pub fn to_js_object<'js>(&self, ctx: &Ctx<'js>) -> Result<Object<'js>> {
        cert_to_js(ctx, self, false)
    }

    pub fn to_js_object_detailed<'js>(&self, ctx: &Ctx<'js>) -> Result<Object<'js>> {
        cert_to_js(ctx, self, true)
    }
}

pub fn parse_cert_der(der: &[u8]) -> CertResult<CertObject> {
    let (_, cert) = X509Certificate::from_der(der).map_err(|e| e.to_string())?;
    Ok(cert_from_x509(&cert, der))
}

fn cert_from_x509(cert: &X509Certificate<'_>, raw: &[u8]) -> CertObject {
    let subject = dn_to_map(cert.subject());
    let issuer = dn_to_map(cert.issuer());
    let subjectaltname = extract_subject_alt_name(cert);
    let valid_from = format_asn1_time(&cert.validity().not_before);
    let valid_to = format_asn1_time(&cert.validity().not_after);
    let serial_number = cert.serial.to_str_radix(16).to_uppercase();
    let fingerprint = fingerprint_hex::<Sha1>(raw);
    let fingerprint256 = fingerprint_hex::<Sha256>(raw);

    CertObject {
        subject,
        issuer,
        subjectaltname,
        valid_from,
        valid_to,
        serial_number,
        fingerprint,
        fingerprint256,
        raw: raw.to_vec(),
        issuer_certificate: None,
    }
}

fn dn_to_map(dn: &X509Name<'_>) -> BTreeMap<String, CnValue> {
    let mut map = BTreeMap::new();
    for rdn in dn.iter() {
        for attr in rdn.iter() {
            if let Ok(s) = attr.as_str() {
                let oid = attr.attr_type().to_id_string();
                let key = oid_to_short_name(&oid);
                map.entry(key.to_string())
                    .and_modify(|v: &mut CnValue| {
                        let existing = std::mem::replace(v, CnValue::Single(String::new()));
                        match existing {
                            CnValue::Single(a) => {
                                *v = CnValue::Multiple(vec![a, s.to_string()]);
                            },
                            CnValue::Multiple(mut list) => {
                                list.push(s.to_string());
                                *v = CnValue::Multiple(list);
                            },
                        }
                    })
                    .or_insert(CnValue::Single(s.to_string()));
            }
        }
    }
    map
}

fn oid_to_short_name(oid: &str) -> &str {
    match oid {
        "2.5.4.3" => "CN",
        "2.5.4.4" => "SN",
        "2.5.4.5" => "serialNumber",
        "2.5.4.6" => "C",
        "2.5.4.7" => "L",
        "2.5.4.8" => "ST",
        "2.5.4.9" => "STREET",
        "2.5.4.10" => "O",
        "2.5.4.11" => "OU",
        "2.5.4.12" => "T",
        "2.5.4.13" => "D",
        "2.5.4.42" => "G",
        "2.5.4.43" => "I",
        "1.2.840.113549.1.9.1" => "emailAddress",
        _ => oid,
    }
}

/// Keep values separate from their presentation. A comma or newline embedded
/// in a value must not create another identity or access description.
struct Name {
    label: &'static str,
    value: String,
    utf8: bool,
}

impl Name {
    fn escaped(&self) -> String {
        use std::fmt::Write as _;
        let mut text = String::new();
        let mut quoted = false;
        for c in self.value.chars() {
            match c {
                '"' | '\\' => {
                    quoted = true;
                    text.push('\\');
                    text.push(c);
                },
                c if c == ',' || c < ' ' || c == '\x7f' || (!self.utf8 && !c.is_ascii()) => {
                    quoted = true;
                    let _ = write!(text, "\\u{:04x}", c as u32);
                },
                c => text.push(c),
            }
        }
        if quoted {
            format!("\"{text}\"")
        } else {
            text
        }
    }
}

fn name_value(name: &GeneralName<'_>) -> Name {
    let latin1 = |bytes: &[u8]| bytes.iter().copied().map(char::from).collect::<String>();
    let (label, value, utf8) = match name {
        GeneralName::DNSName(s) => ("DNS", latin1(s.as_bytes()), false),
        GeneralName::URI(s) => ("URI", latin1(s.as_bytes()), false),
        GeneralName::RFC822Name(s) => ("email", latin1(s.as_bytes()), false),
        GeneralName::Invalid(tag, bytes) => match tag.0 {
            1 => ("email", latin1(bytes), false),
            2 => ("DNS", latin1(bytes), false),
            6 => ("URI", latin1(bytes), false),
            _ => ("othername", "<unsupported>".into(), false),
        },
        GeneralName::IPAddress(bytes) => {
            let text = match *bytes {
                [a, b, c, d] => format!("{a}.{b}.{c}.{d}"),
                data if data.len() == 16 => data
                    .chunks_exact(2)
                    .map(|pair| format!("{:X}", u16::from_be_bytes([pair[0], pair[1]])))
                    .collect::<Vec<_>>()
                    .join(":"),
                data => format!("<invalid length={}>", data.len()),
            };
            ("IP Address", text, false)
        },
        GeneralName::RegisteredID(id) => ("Registered ID", id.to_id_string(), false),
        GeneralName::DirectoryName(dn) => ("DirName", format_dn(dn, true), true),
        GeneralName::OtherName(oid, der) => (
            "othername",
            other_name(&oid.to_id_string(), der).unwrap_or_else(|| "<unsupported>".into()),
            true,
        ),
        GeneralName::X400Address(_) => ("X400Name", "<unsupported>".into(), false),
        GeneralName::EDIPartyName(_) => ("EdiPartyName", "<unsupported>".into(), false),
    };
    Name { label, value, utf8 }
}

fn other_name(oid: &str, der: &[u8]) -> Option<String> {
    use x509_parser::asn1_rs::{Any, Class, Tag};
    let (rest, outer) = Any::from_der(der).ok()?;
    if !rest.is_empty() || outer.class() != Class::ContextSpecific || outer.tag().0 != 0 {
        return None;
    }
    let (rest, inner) = Any::from_der(outer.data).ok()?;
    if !rest.is_empty() || inner.class() != Class::Universal {
        return None;
    }
    let label = match (oid, inner.tag()) {
        ("1.3.6.1.5.5.7.8.5", Tag::Utf8String) => "XmppAddr",
        ("1.3.6.1.5.5.7.8.7", Tag::Ia5String) if inner.data.is_ascii() => "SRVName",
        ("1.3.6.1.5.5.7.8.9", Tag::Utf8String) => "SmtpUTF8Mailbox",
        ("1.3.6.1.4.1.311.20.2.3", Tag::Utf8String) => "UPN",
        _ => return None,
    };
    Some(format!("{label}:{}", std::str::from_utf8(inner.data).ok()?))
}

fn alt_names(cert: &X509Certificate<'_>) -> Vec<Name> {
    cert.extensions()
        .iter()
        .filter_map(|ext| match ext.parsed_extension() {
            ParsedExtension::SubjectAlternativeName(san) => Some(&san.general_names),
            _ => None,
        })
        .flatten()
        .map(name_value)
        .collect()
}

fn extract_subject_alt_name(cert: &X509Certificate<'_>) -> Option<String> {
    let names = alt_names(cert);
    (!names.is_empty()).then(|| {
        names
            .iter()
            .map(|n| format!("{}:{}", n.label, n.escaped()))
            .collect::<Vec<_>>()
            .join(", ")
    })
}

fn descriptions(cert: &X509Certificate<'_>) -> Vec<(String, Name)> {
    let mut result = Vec::new();
    for ext in cert.extensions() {
        if let ParsedExtension::AuthorityInfoAccess(info) = ext.parsed_extension() {
            for entry in &info.accessdescs {
                let name = name_value(&entry.access_location);
                let oid = entry.access_method.to_id_string();
                let method = match oid.as_str() {
                    "1.3.6.1.5.5.7.48.1" => "OCSP",
                    "1.3.6.1.5.5.7.48.2" => "CA Issuers",
                    s => s,
                };
                result.push((format!("{method} - {}", name.label), name));
            }
        }
    }
    result
}

fn format_dn(dn: &X509Name<'_>, directory: bool) -> String {
    use std::fmt::Write as _;
    let mut lines = Vec::new();
    for rdn in dn.iter() {
        let mut parts = Vec::new();
        for attr in rdn.iter() {
            let oid = attr.attr_type().to_id_string();
            let mut line = format!("{}=", oid_to_short_name(&oid));
            if let Ok(text) = attr.as_str() {
                for (index, c) in text.char_indices() {
                    if !directory && (c < ' ' || c == '\x7f') {
                        let _ = write!(line, "\\{:02X}", c as u32);
                    } else {
                        if matches!(c, ',' | '+' | '\\' | '"' | '<' | '>' | ';')
                            || (index == 0 && c == '#')
                            || (c == ' ' && (index == 0 || index + 1 == text.len()))
                        {
                            line.push('\\');
                        }
                        line.push(c);
                    }
                }
            } else {
                line.push('#');
                for byte in attr.as_slice() {
                    let _ = write!(line, "{byte:02X}");
                }
            }
            parts.push(line);
        }
        lines.push(parts.join(if directory { "+" } else { " + " }));
    }
    if directory {
        lines.reverse();
        lines.join(",")
    } else {
        lines.join("\n")
    }
}

pub struct CertificateNames {
    pub subject: String,
    pub issuer: String,
    pub alt: Option<String>,
    pub dns: Vec<String>,
    pub info_access: Option<String>,
}

pub fn names(der: &[u8]) -> CertResult<CertificateNames> {
    let (_, cert) = X509Certificate::from_der(der).map_err(|e| e.to_string())?;
    let access = descriptions(&cert);
    Ok(CertificateNames {
        subject: format_dn(cert.subject(), false),
        issuer: format_dn(cert.issuer(), false),
        alt: extract_subject_alt_name(&cert),
        dns: alt_names(&cert)
            .into_iter()
            .filter_map(|n| (n.label == "DNS").then_some(n.value))
            .collect(),
        info_access: (!access.is_empty()).then(|| {
            access
                .iter()
                .map(|(label, name)| format!("{label}:{}", name.escaped()))
                .collect::<Vec<_>>()
                .join("\n")
        }),
    })
}

fn format_asn1_time(time: &ASN1Time) -> String {
    let d = time.to_datetime();
    format!(
        "{} {:2} {:02}:{:02}:{:02} {:04} GMT",
        &d.month().to_string()[..3],
        d.day(),
        d.hour(),
        d.minute(),
        d.second(),
        d.year()
    )
}

fn fingerprint_hex<D: Digest + Default>(data: &[u8]) -> String {
    let mut hasher = D::new();
    hasher.update(data);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

fn cert_to_js<'js>(ctx: &Ctx<'js>, cert: &CertObject, detailed: bool) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.set("subject", dn_map_to_js(ctx, &cert.subject)?)?;
    obj.set("issuer", dn_map_to_js(ctx, &cert.issuer)?)?;
    if let Some(san) = &cert.subjectaltname {
        obj.set("subjectaltname", san.as_str())?;
    }
    obj.set("valid_from", cert.valid_from.as_str())?;
    obj.set("valid_to", cert.valid_to.as_str())?;
    obj.set("serialNumber", cert.serial_number.as_str())?;
    obj.set("fingerprint", cert.fingerprint.as_str())?;
    obj.set("fingerprint256", cert.fingerprint256.as_str())?;
    obj.set("raw", lexe_buffer::Buffer(cert.raw.clone()).into_js(ctx)?)?;
    if let Ok((_, parsed)) = X509Certificate::from_der(&cert.raw) {
        use x509_parser::public_key::PublicKey;
        obj.set("ca", parsed.is_ca())?;
        let descriptions = descriptions(&parsed);
        if !descriptions.is_empty() {
            let access = Object::new(ctx.clone())?;
            access.set_prototype(None)?;
            for (label, name) in descriptions {
                let values = match access.get::<_, Option<rquickjs::Array>>(label.as_str())? {
                    Some(values) => values,
                    None => rquickjs::Array::new(ctx.clone())?,
                };
                values.set(values.len(), name.value)?;
                access.set(label, values)?;
            }
            obj.set("infoAccess", access)?;
        }
        obj.set("fingerprint512", fingerprint_hex::<Sha512>(&cert.raw))?;
        let spki = parsed.public_key();
        if let Ok(key) = spki.parsed() {
            match key {
                PublicKey::RSA(key) => {
                    let modulus = key.modulus.strip_prefix(&[0]).unwrap_or(key.modulus);
                    obj.set("bits", modulus.len() * 8)?;
                    obj.set(
                        "modulus",
                        modulus
                            .iter()
                            .map(|b| format!("{b:02X}"))
                            .collect::<String>(),
                    )?;
                    if let Ok(e) = key.try_exponent() {
                        obj.set("exponent", format!("0x{e:x}"))?;
                    }
                    obj.set(
                        "pubkey",
                        lexe_buffer::Buffer(spki.raw.to_vec()).into_js(ctx)?,
                    )?;
                },
                PublicKey::EC(_) => {
                    obj.set(
                        "pubkey",
                        lexe_buffer::Buffer(spki.subject_public_key.data.to_vec()).into_js(ctx)?,
                    )?;
                    let curve_oid = spki
                        .algorithm
                        .parameters
                        .as_ref()
                        .and_then(|p| p.as_oid().ok())
                        .map(|o| o.to_id_string());
                    let curve = match curve_oid.as_deref() {
                        Some("1.2.840.10045.3.1.7") => Some(("prime256v1", "P-256", 256)),
                        Some("1.3.132.0.34") => Some(("secp384r1", "P-384", 384)),
                        Some("1.3.132.0.35") => Some(("secp521r1", "P-521", 521)),
                        _ => None,
                    };
                    if let Some((asn1, nist, bits)) = curve {
                        obj.set("asn1Curve", asn1)?;
                        obj.set("nistCurve", nist)?;
                        obj.set("bits", bits)?;
                    }
                },
                _ => {},
            }
        }
    }

    if detailed {
        if let Some(issuer) = &cert.issuer_certificate {
            if cert.raw == issuer.raw && cert.issuer == cert.subject {
                obj.set("issuerCertificate", obj.clone())?;
            } else if cert.raw != issuer.raw {
                obj.set("issuerCertificate", issuer.to_js_object_detailed(ctx)?)?;
            }
        }
    }

    Ok(obj)
}

fn dn_map_to_js<'js>(ctx: &Ctx<'js>, map: &BTreeMap<String, CnValue>) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.set_prototype(None)?;
    for (key, value) in map {
        match value {
            CnValue::Single(s) => {
                obj.set(key.as_str(), s.as_str())?;
            },
            CnValue::Multiple(list) => {
                let array = rquickjs::Array::new(ctx.clone())?;
                for (i, item) in list.iter().enumerate() {
                    array.set(i, item.as_str())?;
                }
                obj.set(key.as_str(), array)?;
            },
        }
    }
    Ok(obj)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fingerprint_format() {
        let fp = fingerprint_hex::<Sha256>(b"test");
        assert!(fp.contains(':'));
        assert_eq!(fp.len(), 32 * 3 - 1);
    }

    #[test]
    fn names_preserve_internal_delimiters() {
        let name = name_value(&GeneralName::DNSName("one.test, DNS:two.test"));
        assert_eq!(name.escaped(), r#""one.test\u002c DNS:two.test""#);
        let uri = name_value(&GeneralName::URI(
            "https://one.test/\r\nOCSP - URI:two.test/",
        ));
        assert_eq!(
            uri.escaped(),
            r#""https://one.test/\u000d\u000aOCSP - URI:two.test/""#
        );
    }
}
