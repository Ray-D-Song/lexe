// SPDX-License-Identifier: Apache-2.0
//! The destination TLS connector wraps this transport. The proxy therefore
//! only sees CONNECT and, for HTTPS targets, the encrypted application stream.
use std::{
    env,
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};

use hyper::{
    header::{HeaderMap, HeaderValue, CONNECTION, PROXY_AUTHORIZATION},
    Uri,
};
use hyper_util::client::legacy::connect::proxy::Tunnel;
use tower_service::Service;
use url::{Position, Url};

use super::{CachedDnsResolver, HttpConnector, HyperBodyError};
#[cfg(feature = "tls-openssl")]
use hyper_openssl::client::legacy::{HttpsConnector, MaybeHttpsStream};
#[cfg(not(feature = "tls-openssl"))]
use hyper_rustls::{HttpsConnector, MaybeHttpsStream};

type Direct = HttpConnector<CachedDnsResolver>;

struct Proxy {
    address: Uri,
    headers: HeaderMap,
}

fn parse(value: &str) -> Result<Proxy, HyperBodyError> {
    let url = Url::parse(value).map_err(|_| "Invalid proxy URL")?;
    if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
        return Err("Expected an HTTP or HTTPS proxy URL".into());
    }
    // Neither the wire authority nor errors and access checks may include
    // credentials, paths, query strings or fragments from the proxy URI.
    let address = format!(
        "{}://{}/",
        url.scheme(),
        &url[Position::BeforeHost..Position::AfterPort]
    )
    .parse()?;
    let mut headers = HeaderMap::new();
    headers.insert(CONNECTION, HeaderValue::from_static("close"));
    if !url.username().is_empty() || url.password().is_some() {
        let user = lexe_url::percent_decode(url.username()).ok_or("Invalid proxy username")?;
        let password = lexe_url::percent_decode(url.password().unwrap_or_default())
            .ok_or("Invalid proxy password")?;
        let encoded = lexe_encoding::bytes_to_b64_string(format!("{user}:{password}").as_bytes());
        let mut auth = HeaderValue::from_str(&format!("Basic {encoded}"))?;
        auth.set_sensitive(true);
        headers.insert(PROXY_AUTHORIZATION, auth);
    }
    Ok(Proxy { address, headers })
}

fn port(uri: &Uri) -> u16 {
    uri.port_u16()
        .unwrap_or(if uri.scheme_str() == Some("https") {
            443
        } else {
            80
        })
}

fn excluded(dst: &Uri, entries: &str) -> bool {
    let Some(host) = dst.host() else { return false };
    let host = host.to_ascii_lowercase();
    entries.split([',', ' ', '\t', '\n']).any(|entry| {
        let entry = entry.trim().to_ascii_lowercase();
        let pattern = match entry.rsplit_once(':') {
            Some((name, p)) if !name.contains(':') || name.ends_with(']') => {
                if p.parse::<u16>().ok() != Some(port(dst)) {
                    return false;
                }
                name
            },
            _ => entry.as_str(),
        };
        if pattern == "*" {
            return true;
        }
        if let Some(suffix) = pattern.strip_prefix('*') {
            return host.ends_with(suffix);
        }
        if pattern.starts_with('.') {
            return host.ends_with(pattern);
        }
        !pattern.is_empty() && host == pattern
    })
}

struct Settings {
    http: Option<String>,
    https: Option<String>,
    no: String,
}
fn variable(name: &str) -> Option<String> {
    env::var(name)
        .or_else(|_| env::var(name.to_ascii_uppercase()))
        .ok()
        .filter(|v| !v.is_empty())
}

static SETTINGS: once_cell::sync::Lazy<Option<Settings>> = once_cell::sync::Lazy::new(|| {
    if env::var("NODE_USE_ENV_PROXY").as_deref() != Ok("1") {
        return None;
    }
    let http = variable("http_proxy");
    let https = variable("https_proxy").or_else(|| http.clone());
    Some(Settings {
        http,
        https,
        no: variable("no_proxy").unwrap_or_default(),
    })
});

fn selected(dst: &Uri) -> Result<Option<Proxy>, HyperBodyError> {
    let Some(settings) = &*SETTINGS else {
        return Ok(None);
    };
    let selected = match dst.scheme_str() {
        Some("http") => &settings.http,
        Some("https") => &settings.https,
        _ => return Ok(None),
    };
    if excluded(dst, &settings.no) {
        return Ok(None);
    }
    selected.as_deref().map(parse).transpose()
}

/// Apply the caller's URL policy to the actual proxy endpoint as well as
/// the target, including on redirects and reuse of a pooled connection.
pub fn proxy_endpoint(dst: &Uri) -> Result<Option<Uri>, HyperBodyError> {
    Ok(selected(dst)?.map(|proxy| proxy.address))
}

#[derive(Clone)]
pub struct Transport(pub(super) Direct);

fn proxy_connector(direct: Direct) -> Result<HttpsConnector<Direct>, HyperBodyError> {
    // Never use the destination's client certificate or certificate policy
    // for the outer connection to an HTTPS proxy.
    #[cfg(not(feature = "tls-openssl"))]
    {
        let config = lexe_tls::TLS_CONFIG
            .as_ref()
            .map_err(|e| e.to_string())?
            .clone();
        Ok(hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(config)
            .https_or_http()
            .enable_http1()
            .wrap_connector(direct))
    }
    #[cfg(feature = "tls-openssl")]
    {
        let config = lexe_tls::build_client_config(lexe_tls::BuildClientConfigOptions {
            reject_unauthorized: true,
            ca: None,
            allow_partial_trust_chain: false,
        })?;
        Ok(HttpsConnector::with_connector(direct, config)?)
    }
}

impl Service<Uri> for Transport {
    type Response = MaybeHttpsStream<<Direct as Service<Uri>>::Response>;
    type Error = HyperBodyError;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.0.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, dst: Uri) -> Self::Future {
        let mut direct = self.0.clone();
        Box::pin(async move {
            let Some(proxy) = selected(&dst)? else {
                return Ok(MaybeHttpsStream::Http(direct.call(dst).await?));
            };
            // Tunnel defaults to 443 for all schemes. CONNECT requires
            // the effective port, including an implicit HTTP port 80.
            let authority = format!(
                "{}:{}",
                dst.host().ok_or("Missing destination host")?,
                port(&dst)
            );
            let target = Uri::builder().authority(authority).build()?;
            let mut tunnel =
                Tunnel::new(proxy.address, proxy_connector(direct)?).with_headers(proxy.headers);
            Ok(tunnel.call(target).await?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_proxy_matches_names_ports_and_ipv6() {
        let dst = "https://api.example.org/path".parse().unwrap();
        assert!(excluded(&dst, "localhost, .EXAMPLE.ORG:443"));
        assert!(!excluded(&dst, "api.example.org:80, .ample.org"));
        assert!(excluded(&"http://[::1]/".parse().unwrap(), "[::1]:80"));
        assert!(excluded(&dst, "*"));
    }
    #[test]
    fn credentials_stay_on_the_proxy_tunnel() {
        let proxy = parse("http://a:%62@[::1]:8080/?unused").unwrap();
        assert_eq!(proxy.address, "http://[::1]:8080/");
        assert_eq!(proxy.headers[PROXY_AUTHORIZATION], "Basic YTpi");
        assert!(proxy.headers[PROXY_AUTHORIZATION].is_sensitive());
        assert!(parse("file:///tmp/").is_err());
    }
}
