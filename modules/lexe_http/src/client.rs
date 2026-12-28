mod proxy;
pub use proxy::proxy_endpoint;

use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use hyper_util::{
    client::legacy::{connect::HttpConnector, Client},
    rt::{TokioExecutor, TokioTimer},
};
use lexe_dns_cache::CachedDnsResolver;
use once_cell::sync::Lazy;

pub type HyperBodyError = Box<dyn std::error::Error + Send + Sync>;

use crate::get_pool_idle_timeout;

#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
use crate::get_http_version;

// Rustls-based TLS backends
#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
mod rustls_client {
    use super::*;
    use hyper_rustls::HttpsConnector;
    use lexe_tls::TLS_CONFIG;
    use rustls::ClientConfig;

    #[cfg(feature = "http2")]
    use crate::HttpVersion;

    pub(crate) type RequestConnector = HttpsConnector<proxy::Transport>;

    pub static HTTP_CLIENT: Lazy<Result<HyperClient, Box<dyn std::error::Error + Send + Sync>>> =
        Lazy::new(|| build_client(None));

    /// Dedicated pooled client for `fetch()` that negotiates HTTP/2 via TLS
    /// ALPN when built with `http2` while still speaking HTTP/1.1 cleanly.
    pub static FETCH_HTTP_CLIENT: Lazy<
        Result<HyperClient, Box<dyn std::error::Error + Send + Sync>>,
    > = Lazy::new(|| build_client_with_alpn(None, cfg!(feature = "http2")));

    pub fn build_client(
        tls_config: Option<ClientConfig>,
    ) -> Result<HyperClient, Box<dyn std::error::Error + Send + Sync>> {
        let allow_h2 = match get_http_version() {
            #[cfg(feature = "http2")]
            HttpVersion::Http2 => true,
            _ => false,
        };
        build_client_with_alpn(tls_config, allow_h2)
    }

    pub fn build_client_with_alpn(
        tls_config: Option<ClientConfig>,
        allow_h2: bool,
    ) -> Result<HyperClient, Box<dyn std::error::Error + Send + Sync>> {
        Ok(client_from_connector(build_connector(
            tls_config, allow_h2,
        )?))
    }

    pub(crate) fn build_connector(
        tls_config: Option<ClientConfig>,
        allow_h2: bool,
    ) -> Result<RequestConnector, HyperBodyError> {
        let config = if let Some(tls_config) = tls_config {
            tls_config
        } else {
            match &*TLS_CONFIG {
                Ok(tls_config) => tls_config.clone(),
                Err(e) => return Err(e.to_string().into()),
            }
        };

        let builder = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(config)
            .https_or_http();

        let mut cache_dns_connector = CachedDnsResolver::new().into_http_connector();
        cache_dns_connector.enforce_http(false);
        let cache_dns_connector = proxy::Transport(cache_dns_connector);

        let https = if allow_h2 {
            #[cfg(feature = "http2")]
            {
                builder
                    .enable_all_versions()
                    .wrap_connector(cache_dns_connector)
            }
            #[cfg(not(feature = "http2"))]
            {
                builder.enable_http1().wrap_connector(cache_dns_connector)
            }
        } else {
            builder.enable_http1().wrap_connector(cache_dns_connector)
        };

        Ok(https)
    }
}

// OpenSSL TLS backend
#[cfg(feature = "tls-openssl")]
mod openssl_client {
    use super::*;
    use hyper_openssl::client::legacy::HttpsConnector;
    use lexe_tls::TLS_CONFIG;
    use openssl::ssl::SslConnectorBuilder;

    pub(crate) type RequestConnector = HttpsConnector<proxy::Transport>;

    pub static HTTP_CLIENT: Lazy<Result<HyperClient, Box<dyn std::error::Error + Send + Sync>>> =
        Lazy::new(|| build_client(None));

    pub static FETCH_HTTP_CLIENT: Lazy<
        Result<HyperClient, Box<dyn std::error::Error + Send + Sync>>,
    > = Lazy::new(|| build_client(None));

    pub fn build_client(
        tls_config: Option<SslConnectorBuilder>,
    ) -> Result<HyperClient, Box<dyn std::error::Error + Send + Sync>> {
        Ok(client_from_connector(build_connector(
            tls_config,
            cfg!(feature = "http2"),
        )?))
    }

    pub(crate) fn build_connector(
        tls_config: Option<SslConnectorBuilder>,
        allow_h2: bool,
    ) -> Result<RequestConnector, HyperBodyError> {
        let connector = if let Some(tls_config) = tls_config {
            tls_config
        } else {
            match TLS_CONFIG.as_ref() {
                Ok(_builder) => {
                    // Clone the builder by creating a new one with same settings
                    lexe_tls::build_client_config(lexe_tls::BuildClientConfigOptions {
                        reject_unauthorized: true,
                        ca: None,
                        allow_partial_trust_chain: false,
                    })?
                },
                Err(e) => return Err(e.to_string().into()),
            }
        };

        let mut cache_dns_connector = CachedDnsResolver::new().into_http_connector();
        cache_dns_connector.enforce_http(false);
        let cache_dns_connector = proxy::Transport(cache_dns_connector);

        let mut https = HttpsConnector::with_connector(cache_dns_connector, connector)?;
        https.set_callback(move |ssl, _| {
            if allow_h2 {
                ssl.set_alpn_protos(b"\x02h2\x08http/1.1")?;
            } else {
                ssl.set_alpn_protos(b"\x08http/1.1")?;
            }
            Ok(())
        });

        Ok(https)
    }
}

// Re-export based on feature
#[cfg(any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola"))]
pub use rustls_client::*;

#[cfg(feature = "tls-openssl")]
pub use openssl_client::*;

/// Retain the configured transport so a misdirected request can use an
/// empty connection pool without losing the caller's proxy or TLS settings.
#[derive(Clone)]
pub struct HyperClient {
    client: Client<RequestConnector, BoxBody<Bytes, HyperBodyError>>,
    connector: RequestConnector,
}

impl HyperClient {
    pub fn fresh(&self) -> Self {
        client_from_connector(self.connector.clone())
    }

    pub fn request(
        &self,
        request: hyper::Request<BoxBody<Bytes, HyperBodyError>>,
    ) -> hyper_util::client::legacy::ResponseFuture {
        self.client.request(request)
    }
}

/// An empty redirect can return its HTTP/1.1 connection to the pool before
/// the transport has observed the peer's FIN. Retire just that connection
/// when persistence is implicit. A POST may already have reached the peer
/// by the time a send fails, so retrying it would be unsafe.
pub async fn fetch_request(
    client: &HyperClient,
    mut request: hyper::Request<BoxBody<Bytes, HyperBodyError>>,
) -> Result<hyper::Response<hyper::body::Incoming>, hyper_util::client::legacy::Error> {
    let connection = hyper_util::client::legacy::connect::capture_connection(&mut request);
    let response = client.request(request).await?;
    if response.status() == hyper::StatusCode::MISDIRECTED_REQUEST
        || (response.version() == hyper::Version::HTTP_11
            && matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308)
            && response.headers().contains_key(hyper::header::LOCATION)
            && !response.headers().contains_key(hyper::header::CONNECTION))
    {
        if let Some(info) = connection.connection_metadata().as_ref() {
            info.poison();
        }
    }
    Ok(response)
}

pub(crate) fn client_from_connector(connector: RequestConnector) -> HyperClient {
    let client = Client::builder(TokioExecutor::new())
        .pool_idle_timeout(get_pool_idle_timeout())
        .pool_timer(TokioTimer::new())
        .build(connector.clone());
    HyperClient { client, connector }
}
