// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::result::Result as StdResult;

#[cfg(any(
    feature = "http",
    feature = "https",
    feature = "tls-ring",
    feature = "tls-aws-lc",
    feature = "tls-graviola",
    feature = "tls-openssl"
))]
use std::env;

#[cfg(any(feature = "http", feature = "https"))]
use tracing::warn;

#[cfg(any(
    feature = "http",
    feature = "https",
    feature = "tls-ring",
    feature = "tls-aws-lc",
    feature = "tls-graviola",
    feature = "tls-openssl"
))]
use crate::environment;

#[cfg(any(feature = "http", feature = "https"))]
use crate::modules::https::{set_http_version, set_pool_idle_timeout_seconds, HttpVersion};

#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
use std::{fs::File, io};

#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
use rustls::{pki_types::CertificateDer, version, SupportedProtocolVersion};

#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
use crate::modules::tls::root_ca::set_extra_ca_certs;
#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
use crate::modules::tls::set_tls_versions;

#[cfg(feature = "tls-openssl")]
use crate::modules::tls::set_tls_version;

pub fn init() -> StdResult<(), Box<dyn std::error::Error + Send + Sync>> {
    #[cfg(any(feature = "http", feature = "https"))]
    if let Some(pool_idle_timeout) = build_pool_idle_timeout() {
        set_pool_idle_timeout_seconds(pool_idle_timeout);
    }

    #[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
    {
        if let Some(extra_ca_certs) = build_extra_ca_certs()? {
            set_extra_ca_certs(extra_ca_certs);
        }
        set_tls_versions(build_tls_versions());
    }

    #[cfg(feature = "tls-openssl")]
    {
        set_tls_version(build_tls_version_openssl());
    }

    #[cfg(any(feature = "http", feature = "https"))]
    set_http_version(build_http_version());

    Ok(())
}

#[cfg(any(feature = "http", feature = "https"))]
fn build_pool_idle_timeout() -> Option<u64> {
    let Ok(env_value) = env::var(environment::ENV_LEXE_NET_POOL_IDLE_TIMEOUT) else {
        return None;
    };
    let Ok(pool_idle_timeout) = env_value.parse::<u64>() else {
        return None;
    };

    if pool_idle_timeout > 300 {
        warn!(
            r#""{}" is exceeds 300s (5min), risking errors due to possible server connection closures."#,
            environment::ENV_LEXE_NET_POOL_IDLE_TIMEOUT
        )
    }
    Some(pool_idle_timeout)
}

#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
fn build_extra_ca_certs() -> StdResult<Option<Vec<CertificateDer<'static>>>, io::Error> {
    let (path, optional) = match env::var_os(environment::ENV_LEXE_EXTRA_CA_CERTS) {
        Some(path) => (path, false),
        None => match env::var_os("NODE_EXTRA_CA_CERTS") {
            Some(path) => (path, true),
            None => return Ok(None),
        },
    };
    if path.is_empty() {
        return Ok(None);
    }
    let load = || {
        let mut reader = io::BufReader::new(File::open(&path)?);
        rustls_pemfile::certs(&mut reader).collect::<io::Result<Vec<_>>>()
    };
    match load() {
        Ok(certs) => Ok(Some(certs)),
        Err(error) if optional => {
            // Node treats extra CAs as additive. Keep the existing trust
            // store and verification settings when the file is unreadable.
            eprintln!(
                "Warning: Ignoring extra certs from `{}`, load failed: {error}",
                path.to_string_lossy()
            );
            Ok(None)
        },
        Err(error) => Err(io::Error::new(
            error.kind(),
            format!("Failed to load extra CA certificates file: {error}"),
        )),
    }
}

#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
fn build_tls_versions() -> Vec<&'static SupportedProtocolVersion> {
    let (min, max) = crate::modules::tls::version::default_versions();
    if min == max {
        return vec![min.to_rustls()];
    }
    match env::var(environment::ENV_LEXE_TLS_VERSION).as_deref() {
        Ok("1.3") => vec![&version::TLS13, &version::TLS12],
        _ => vec![&version::TLS12],
    }
}

#[cfg(feature = "tls-openssl")]
fn build_tls_version_openssl() -> Option<openssl::ssl::SslVersion> {
    match env::var(environment::ENV_LEXE_TLS_VERSION).as_deref() {
        Ok("1.3") => Some(openssl::ssl::SslVersion::TLS1_3),
        _ => Some(
            crate::modules::tls::version::default_versions()
                .0
                .to_openssl(),
        ),
    }
}

#[cfg(any(feature = "http", feature = "https"))]
fn build_http_version() -> HttpVersion {
    match env::var(environment::ENV_LEXE_HTTP_VERSION).as_deref() {
        Ok("2") => HttpVersion::Http2,
        _ => HttpVersion::Http1_1,
    }
}
