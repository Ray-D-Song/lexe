// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Node-compatible `X509Certificate`.

use const_oid::db::{rfc5912, rfc8410};
use der::{Decode, Encode};
use lexe_buffer::Buffer;
use lexe_utils::result::ResultExt;
use rquickjs::{
    class::Trace, function::Constructor, Class, Ctx, Exception, JsLifetime, Object, Result, Value,
};
use x509_cert::{
    ext::pkix::{
        name::GeneralName, AuthorityKeyIdentifier, BasicConstraints, ExtendedKeyUsage, KeyUsage,
        SubjectAltName, SubjectKeyIdentifier,
    },
    time::Time,
    Certificate,
};

use crate::{
    classic::{verify_material_bytes, DsaEncoding},
    hash::HashAlgorithm,
    key_object::{
        encode_pem, parse_public_key_from_spki_der, parse_public_key_value,
        value_to_bytes_with_encoding, KeyObject,
    },
    provider::{CryptoProvider, SimpleDigest},
    CRYPTO_PROVIDER,
};

#[rquickjs::class]
#[derive(Trace, JsLifetime)]
pub struct X509Certificate {
    #[qjs(skip_trace)]
    cert: Certificate,
    #[qjs(skip_trace)]
    names: lexe_x509::CertificateNames,
    raw_der: Vec<u8>,
}

fn format_colon_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().saturating_mul(3));
    for (i, b) in bytes.iter().enumerate() {
        if i > 0 {
            out.push(':');
        }
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02X}");
    }
    out
}

fn month_abbr(m: u8) -> &'static str {
    match m {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        12 => "Dec",
        _ => "Jan",
    }
}

fn format_openssl_time(time: &Time) -> String {
    let dt = time.to_date_time();
    format!(
        "{} {:2} {:02}:{:02}:{:02} {:04} GMT",
        month_abbr(dt.month()),
        dt.day(),
        dt.hour(),
        dt.minutes(),
        dt.seconds(),
        dt.year()
    )
}

fn time_to_js_date<'js>(ctx: &Ctx<'js>, time: &Time) -> Result<Value<'js>> {
    let ms = time.to_unix_duration().as_millis() as f64;
    let date_ctor: Constructor = ctx.globals().get("Date")?;
    date_ctor.construct((ms,))
}

// These flags implement the explicit X509Certificate.checkHost query.
// TLS chain and server identity verification remain with the TLS provider.
struct HostCheck {
    host: String,
    wildcards: bool,
    partial: bool,
    multi_label: bool,
    single_label_subdomains: bool,
}

impl HostCheck {
    fn matches(&self, pattern: &str) -> bool {
        let host = self.host.as_str();
        if host.is_empty() || pattern.contains('\0') {
            return false;
        }
        if pattern.eq_ignore_ascii_case(host) {
            return true;
        }
        let pattern = pattern.to_ascii_lowercase();
        // A reference beginning with a dot requests a subdomain match,
        // even when wildcard expansion in the certificate is disabled.
        if host.starts_with('.') && host.len() > 1 {
            return pattern.strip_suffix(host).is_some_and(|prefix| {
                !prefix.is_empty() && !(self.single_label_subdomains && prefix.contains('.'))
            });
        }
        if !self.wildcards || !pattern.is_ascii() || !host.is_ascii() {
            return false;
        }
        let Some((label, domain)) = pattern.split_once('.') else {
            return false;
        };
        // One star, at an edge of the leftmost label, with at least two
        // literal labels after it. Never expand a partial IDNA A-label.
        let Some((prefix, suffix)) = label.split_once('*') else {
            return false;
        };
        let full = label == "*";
        if (!prefix.is_empty() && !suffix.is_empty())
            || (!full && (!self.partial || label.starts_with("xn--") || host.starts_with("xn--")))
            || !domain.contains('.')
            || domain
                .split('.')
                .any(|part| part.is_empty() || part.starts_with('-') || part.ends_with('-'))
            || pattern.starts_with('-')
            || label.ends_with('-')
            || !prefix
                .bytes()
                .chain(suffix.bytes())
                .chain(domain.bytes())
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.'))
        {
            return false;
        }
        let Some(value) = host
            .strip_suffix(&pattern[label.len()..])
            .and_then(|s| s.strip_prefix(prefix))
            .and_then(|s| s.strip_suffix(suffix))
        else {
            return false;
        };
        (!full || !value.is_empty())
            && value.bytes().all(|c| {
                c.is_ascii_alphanumeric() || c == b'-' || (c == b'.' && full && self.multi_label)
            })
    }
}

#[rquickjs::methods]
impl X509Certificate {
    #[qjs(constructor)]
    pub fn new<'js>(ctx: Ctx<'js>, buffer: Value<'js>) -> Result<Self> {
        let bytes = value_to_bytes_with_encoding(&ctx, &buffer, Some("utf8"), "buffer")?;
        let cert = if bytes
            .windows(27)
            .any(|w| w == b"-----BEGIN CERTIFICATE-----")
        {
            let (label, der) = der::pem::decode_vec(&bytes)
                .map_err(|e| Exception::throw_message(&ctx, &format!("Invalid X.509 PEM: {e}")))?;
            if label != "CERTIFICATE" {
                return Err(Exception::throw_message(
                    &ctx,
                    &format!("Expected CERTIFICATE PEM, got {label}"),
                ));
            }
            Certificate::from_der(&der).map_err(|e| {
                Exception::throw_message(&ctx, &format!("Invalid X.509 certificate: {e}"))
            })?
        } else {
            Certificate::from_der(&bytes)
                .map_err(|e| Exception::throw_message(&ctx, &format!("Invalid X.509 DER: {e}")))?
        };
        let raw_der = cert.to_der().map_err(|e| {
            Exception::throw_message(&ctx, &format!("Failed to encode certificate DER: {e}"))
        })?;
        let names = lexe_x509::names(&raw_der).or_throw(&ctx)?;
        Ok(Self {
            cert,
            raw_der,
            names,
        })
    }

    #[qjs(get, configurable)]
    pub fn raw(&self) -> Buffer {
        Buffer(self.raw_der.clone())
    }

    #[qjs(get, configurable)]
    pub fn subject(&self) -> String {
        self.names.subject.clone()
    }

    #[qjs(get, configurable)]
    pub fn issuer(&self) -> String {
        self.names.issuer.clone()
    }

    #[qjs(get, configurable, rename = "serialNumber")]
    pub fn serial_number(&self) -> String {
        let bytes = self.cert.tbs_certificate().serial_number().as_bytes();
        let trimmed = match bytes.iter().position(|&b| b != 0) {
            Some(idx) => &bytes[idx..],
            None => &[0u8],
        };
        let mut out = String::with_capacity(trimmed.len() * 2);
        for b in trimmed {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{b:02X}");
        }
        out
    }

    #[qjs(get, configurable, rename = "validFrom")]
    pub fn valid_from(&self) -> String {
        format_openssl_time(&self.cert.tbs_certificate().validity().not_before)
    }

    #[qjs(get, configurable, rename = "validTo")]
    pub fn valid_to(&self) -> String {
        format_openssl_time(&self.cert.tbs_certificate().validity().not_after)
    }

    #[qjs(get, configurable, rename = "validFromDate")]
    pub fn valid_from_date<'js>(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        time_to_js_date(&ctx, &self.cert.tbs_certificate().validity().not_before)
    }

    #[qjs(get, configurable, rename = "validToDate")]
    pub fn valid_to_date<'js>(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        time_to_js_date(&ctx, &self.cert.tbs_certificate().validity().not_after)
    }

    #[qjs(get, configurable)]
    pub fn fingerprint(&self) -> String {
        let mut h = CRYPTO_PROVIDER.digest(HashAlgorithm::Sha1);
        h.update(&self.raw_der);
        format_colon_hex(&h.finalize())
    }

    #[qjs(get, configurable)]
    pub fn fingerprint256(&self) -> String {
        let mut h = CRYPTO_PROVIDER.digest(HashAlgorithm::Sha256);
        h.update(&self.raw_der);
        format_colon_hex(&h.finalize())
    }

    #[qjs(get, configurable)]
    pub fn fingerprint512(&self) -> String {
        let mut h = CRYPTO_PROVIDER.digest(HashAlgorithm::Sha512);
        h.update(&self.raw_der);
        format_colon_hex(&h.finalize())
    }

    #[qjs(get, configurable, rename = "publicKey")]
    pub fn public_key<'js>(&self, ctx: Ctx<'js>) -> Result<Class<'js, KeyObject>> {
        let spki_der = self
            .cert
            .tbs_certificate()
            .subject_public_key_info()
            .to_der()
            .map_err(|e| {
                Exception::throw_message(&ctx, &format!("Invalid SPKI in certificate: {e}"))
            })?;
        let mat = parse_public_key_from_spki_der(&spki_der).or_throw(&ctx)?;
        KeyObject::from_material(mat).into_instance(ctx)
    }

    #[qjs(get, configurable)]
    pub fn ca(&self) -> bool {
        matches!(
            self.cert
                .tbs_certificate()
                .get_extension::<BasicConstraints>(),
            Ok(Some((_, bc))) if bc.ca
        )
    }

    #[qjs(get, configurable, rename = "subjectAltName")]
    pub fn subject_alt_name(&self) -> Option<String> {
        self.names.alt.clone()
    }

    #[qjs(get, configurable, rename = "infoAccess")]
    pub fn info_access(&self) -> Option<String> {
        self.names.info_access.clone()
    }

    #[qjs(get, configurable, rename = "keyUsage")]
    pub fn key_usage<'js>(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        use rquickjs::IntoJs;
        match self
            .cert
            .tbs_certificate()
            .get_extension::<ExtendedKeyUsage>()
        {
            Ok(Some((_, usage))) => usage
                .0
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .into_js(&ctx),
            _ => Ok(Value::new_undefined(ctx)),
        }
    }

    #[qjs(rename = "checkIP")]
    pub fn check_ip<'js>(&self, ctx: Ctx<'js>, ip: String) -> Result<Value<'js>> {
        use rquickjs::IntoJs;
        let address = ip.parse::<std::net::IpAddr>().map_err(|_| {
            lexe_utils::error::with_code(
                &ctx,
                Exception::throw_type(&ctx, "Invalid IP address"),
                "ERR_INVALID_ARG_VALUE",
            )
        })?;
        if let Ok(Some((_, names))) = self
            .cert
            .tbs_certificate()
            .get_extension::<SubjectAltName>()
        {
            if names.0.contains(&GeneralName::from(address)) {
                return ip.into_js(&ctx);
            }
        }
        Ok(Value::new_undefined(ctx))
    }

    #[qjs(rename = "checkEmail")]
    pub fn check_email<'js>(
        &self,
        ctx: Ctx<'js>,
        email: String,
        subject: String,
    ) -> Result<Value<'js>> {
        use rquickjs::IntoJs;
        let matches = |candidate: &str| match (email.rsplit_once('@'), candidate.rsplit_once('@')) {
            (Some((local, domain)), Some((left, right))) => {
                local == left && domain.eq_ignore_ascii_case(right)
            },
            _ => candidate == email,
        };
        let tbs = self.cert.tbs_certificate();
        let mut has_email = false;
        if let Ok(Some((_, names))) = tbs.get_extension::<SubjectAltName>() {
            for name in &names.0 {
                if let GeneralName::Rfc822Name(value) = name {
                    has_email = true;
                    if matches(value.as_str()) {
                        return email.into_js(&ctx);
                    }
                }
            }
        }
        if subject == "always" || (!has_email && subject != "never") {
            if let Ok(Some(value)) = tbs.subject().email_address() {
                if matches(value.as_str()) {
                    return email.into_js(&ctx);
                }
            }
        }
        Ok(Value::new_undefined(ctx))
    }

    // This is an issuer identification check. Signature verification is
    // a separate public operation, as is validation of a trust chain.
    #[qjs(rename = "checkIssued")]
    pub fn check_issued<'js>(&self, other: Class<'js, X509Certificate>) -> bool {
        let item = self.cert.tbs_certificate();
        let other = other.borrow();
        let issuer = other.cert.tbs_certificate();
        if item.issuer() != issuer.subject() {
            return false;
        }
        match issuer.get_extension::<KeyUsage>() {
            Err(_) => return false,
            Ok(Some((_, usage))) if !usage.key_cert_sign() => return false,
            _ => {},
        }
        let authority = match item.get_extension::<AuthorityKeyIdentifier>() {
            Ok(Some((_, id))) => id,
            Ok(None) => return true,
            Err(_) => return false,
        };
        if let Some(id) = authority.key_identifier {
            match issuer.get_extension::<SubjectKeyIdentifier>() {
                Err(_) => return false,
                Ok(Some((_, subject))) if subject.0 != id => return false,
                _ => {},
            }
        }
        if authority
            .authority_cert_serial_number
            .as_ref()
            .is_some_and(|id| id != issuer.serial_number())
        {
            return false;
        }
        if let Some(names) = authority.authority_cert_issuer {
            if let Some(name) = names.iter().find_map(|n| match n {
                GeneralName::DirectoryName(name) => Some(name),
                _ => None,
            }) {
                if name != issuer.issuer() {
                    return false;
                }
            }
        }
        true
    }

    #[qjs(rename = "checkPrivateKey")]
    pub fn check_private_key<'js>(
        &self,
        ctx: Ctx<'js>,
        key: Class<'js, KeyObject>,
    ) -> Result<bool> {
        let key = key.borrow();
        if key.key_type() != "private" {
            return Err(lexe_utils::error::with_code(
                &ctx,
                Exception::throw_type(&ctx, "Expected a private key"),
                "ERR_INVALID_ARG_VALUE",
            ));
        }
        let public = KeyObject::from_material(key.derive_public_material().or_throw(&ctx)?);
        let cert = self.public_key(ctx.clone())?;
        let equal = cert.borrow().same_material(&ctx, &public)?;
        Ok(equal)
    }

    #[qjs(rename = "toLegacyObject")]
    pub fn to_legacy_object<'js>(&self, ctx: Ctx<'js>) -> Result<Object<'js>> {
        lexe_x509::parse_cert_der(&self.raw_der)
            .or_throw(&ctx)?
            .to_js_object(&ctx)
    }

    #[qjs(rename = "checkHost")]
    pub fn check_host<'js>(
        &self,
        ctx: Ctx<'js>,
        name: String,
        options: Object<'js>,
    ) -> Result<Value<'js>> {
        let check = HostCheck {
            host: name.to_ascii_lowercase(),
            wildcards: options.get::<_, Option<bool>>("wildcards")?.unwrap_or(true),
            partial: options
                .get::<_, Option<bool>>("partialWildcards")?
                .unwrap_or(true),
            multi_label: options
                .get::<_, Option<bool>>("multiLabelWildcards")?
                .unwrap_or(false),
            single_label_subdomains: options
                .get::<_, Option<bool>>("singleLabelSubdomains")?
                .unwrap_or(false),
        };
        let use_subject_cn = match options.get::<_, String>("subject")?.as_str() {
            "never" => false,
            "always" => true,
            _ => self.names.dns.is_empty(),
        };
        for dns in &self.names.dns {
            if check.matches(dns) {
                return Ok(rquickjs::String::from_str(ctx, dns)?.into_value());
            }
        }
        if use_subject_cn {
            if let Ok(Some(cn)) = self.cert.tbs_certificate().subject().common_name() {
                let cn_str = cn.value();
                if check.matches(&cn_str) {
                    return Ok(rquickjs::String::from_str(ctx, &cn_str)?.into_value());
                }
            }
        }
        Ok(Value::new_undefined(ctx))
    }

    pub fn verify<'js>(&self, ctx: Ctx<'js>, public_key: Value<'js>) -> Result<bool> {
        let ko = parse_public_key_value(&ctx, public_key)?;
        let tbs_der = self.cert.tbs_certificate().to_der().map_err(|e| {
            Exception::throw_message(&ctx, &format!("Failed to encode TBSCertificate: {e}"))
        })?;
        let sig_bytes = self.cert.signature().raw_bytes();
        let sig_oid = self.cert.signature_algorithm().oid;

        let hash_opt = if sig_oid == rfc5912::SHA_256_WITH_RSA_ENCRYPTION
            || sig_oid == rfc5912::ECDSA_WITH_SHA_256
        {
            Some(HashAlgorithm::Sha256)
        } else if sig_oid == rfc5912::SHA_384_WITH_RSA_ENCRYPTION
            || sig_oid == rfc5912::ECDSA_WITH_SHA_384
        {
            Some(HashAlgorithm::Sha384)
        } else if sig_oid == rfc5912::SHA_512_WITH_RSA_ENCRYPTION
            || sig_oid == rfc5912::ECDSA_WITH_SHA_512
        {
            Some(HashAlgorithm::Sha512)
        } else if sig_oid == rfc5912::SHA_1_WITH_RSA_ENCRYPTION {
            Some(HashAlgorithm::Sha1)
        } else if sig_oid == rfc8410::ID_ED_25519 {
            None
        } else {
            return Err(Exception::throw_message(
                &ctx,
                &format!("Unsupported certificate signature algorithm OID: {sig_oid}"),
            ));
        };

        verify_material_bytes(
            &ko.material,
            hash_opt,
            &tbs_der,
            sig_bytes,
            None,
            None,
            DsaEncoding::Der,
        )
        .or_throw(&ctx)
    }

    #[qjs(rename = "toString")]
    pub fn to_pem_string(&self, ctx: Ctx<'_>) -> Result<String> {
        encode_pem("CERTIFICATE", &self.raw_der).or_throw(&ctx)
    }

    #[qjs(rename = "toJSON")]
    pub fn to_json(&self, ctx: Ctx<'_>) -> Result<String> {
        self.to_pem_string(ctx)
    }
}

#[allow(dead_code)]
fn _check_obj(_: Object<'_>) {}

#[cfg(test)]
mod tests {
    use super::HostCheck;

    #[test]
    fn only_expand_valid_leftmost_wildcards() {
        let mut check = HostCheck {
            host: "api.example.com".into(),
            wildcards: true,
            partial: true,
            multi_label: false,
            single_label_subdomains: false,
        };
        assert!(check.matches("AP*.example.com"));
        assert!(check.matches("*pi.example.com"));
        for invalid in [
            "a*i.example.com",
            "**.example.com",
            "*.com",
            "api.*.com",
            "*.example.com\0",
        ] {
            assert!(!check.matches(invalid));
        }
        check.partial = false;
        assert!(!check.matches("ap*.example.com"));
        assert!(check.matches("*.example.com"));
        check.partial = true;
        check.host = "xn--abc.example.com".into();
        assert!(!check.matches("xn--*.example.com"));
    }
}
