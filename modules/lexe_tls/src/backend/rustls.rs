// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::collections::VecDeque;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, RwLock};

use once_cell::sync::Lazy;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{
    ClientSessionStore, ResolvesClientCert, Resumption, Tls12ClientSessionValue,
    Tls13ClientSessionValue,
};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::{
    ClientHello, ProducesTickets, ResolvesServerCert, ServerSessionMemoryCache,
    StoresServerSessions,
};
use rustls::{
    ClientConfig, DigitallySignedStruct, DistinguishedName, Error, HandshakeKind, NamedGroup,
    ServerConfig, SignatureScheme,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::{server::StartHandshake, LazyConfigAcceptor, TlsAcceptor, TlsConnector};
use webpki::{EndEntityCert, KeyUsage};

use crate::backend::{
    AcceptOptions, ClientTlsStream, ConnectOptions, ServerTlsStream, TlsConnectionInfo,
    VerifyRecord,
};
use crate::pem::pem_certs_to_der;
#[cfg(test)]
use crate::root_ca::load_rustls_trust;
use crate::root_ca::TrustStore;
use crate::secure_context::SecureContext;
use crate::sni::SniRegistry;
use crate::version::rustls_protocol_versions;

// A JS session is a process-local capability, never a serialization of
// private Rustls state. Only the provider can decide whether to resume.
// In particular, an application's input must never become a cache key.
#[derive(PartialEq, Eq, Hash)]
struct SessionScope {
    use_default_identity: bool,
    no_ticket: bool,
    request_ocsp: bool,
    identity: String,
    sni: Option<String>,
    reject_unauthorized: bool,
    ca: Option<Vec<Vec<u8>>>,
    additional_ca: Vec<Vec<u8>>,
    crls: Vec<Vec<u8>>,
    allow_partial_trust_chain: bool,
    cert_chain: Vec<Vec<u8>>,
    min: crate::version::TlsVersion,
    max: crate::version::TlsVersion,
    alpn: Option<Vec<u8>>,
    ciphers: Option<String>,
    sigalgs: Option<String>,
}

impl From<&ConnectOptions> for SessionScope {
    fn from(opts: &ConnectOptions) -> Self {
        Self {
            use_default_identity: opts.use_default_identity,
            ..Self::new(
                &opts.context,
                opts.identity_name.clone(),
                opts.sni_name.clone(),
                opts.reject_unauthorized,
            )
        }
    }
}

/// Only servers with the same certificate chains, authentication policy
/// and protocol settings may look up each other's stateful sessions.
#[cfg(unix)]
pub(crate) fn session_namespace(
    context: &SecureContext,
    session_id: &str,
    reject: bool,
) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    use std::hash::{Hash, Hasher};
    struct Namespace(Sha256);
    impl Hasher for Namespace {
        fn write(&mut self, bytes: &[u8]) {
            self.0.update(bytes);
        }
        fn finish(&self) -> u64 {
            u64::from_be_bytes(self.0.clone().finalize()[..8].try_into().unwrap())
        }
    }
    let mut ns = Namespace(Sha256::new());
    SessionScope::new(context, session_id.to_owned(), None, reject).hash(&mut ns);
    context.honor_cipher_order.hash(&mut ns);
    for id in &context.additional_identities {
        id.cert_chain.hash(&mut ns);
    }
    ns.0.finalize().into()
}

impl SessionScope {
    fn new(
        ctx: &SecureContext,
        identity: String,
        sni: Option<String>,
        reject_unauthorized: bool,
    ) -> Self {
        Self {
            use_default_identity: false,
            no_ticket: ctx.no_ticket,
            request_ocsp: ctx.request_ocsp,
            identity,
            sni,
            reject_unauthorized,
            ca: ctx.ca.clone(),
            additional_ca: ctx.additional_ca.clone(),
            crls: ctx.crls.clone(),
            allow_partial_trust_chain: ctx.allow_partial_trust_chain,
            cert_chain: ctx.cert_chain.clone(),
            min: ctx.min_version,
            max: ctx.max_version,
            alpn: ctx.alpn_protocols.clone(),
            ciphers: ctx.ciphers.clone(),
            sigalgs: ctx.sigalgs.clone(),
        }
    }
}

#[derive(Default)]
struct ClientSessionQueue {
    kx_hint: Option<NamedGroup>,
    tls12: Option<Tls12ClientSessionValue>,
    tls13: VecDeque<Tls13ClientSessionValue>,
}

struct ClientSession {
    scope: SessionScope,
    verifier: Arc<dyn ServerCertVerifier>,
    client_creds: Arc<dyn ResolvesClientCert>,
    queue: Mutex<ClientSessionQueue>,
}

type ClientSessionEntry = (Vec<u8>, Arc<ClientSession>);
static CLIENT_SESSIONS: Lazy<Mutex<VecDeque<ClientSessionEntry>>> =
    Lazy::new(|| Mutex::new(VecDeque::with_capacity(256)));

pub(crate) fn random_session_handle() -> Result<Vec<u8>, &'static str> {
    let mut handle = vec![0; 32];
    get_crypto_provider()
        .secure_random
        .fill(&mut handle)
        .map_err(|_| "could not allocate a random TLS session handle")?;
    Ok(handle)
}

fn lookup_client_session(token: &[u8], scope: &SessionScope) -> Option<Arc<ClientSession>> {
    CLIENT_SESSIONS
        .lock()
        .ok()?
        .iter()
        .find(|(key, entry)| key == token && &entry.scope == scope)
        .map(|(_, entry)| Arc::clone(entry))
}

// Keep the read and write sides separate. New tickets must not change
// another connection's verifier, identity, or set of available tickets.
struct LexeClientSessionStore {
    previous: Option<Arc<ClientSession>>,
    current: Arc<ClientSession>,
    resumed: std::sync::atomic::AtomicBool,
    session_slot: Option<Arc<Mutex<Option<Vec<u8>>>>>,
    session_notify: Option<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>,
}

impl std::fmt::Debug for LexeClientSessionStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LexeClientSessionStore")
            .finish_non_exhaustive()
    }
}

impl LexeClientSessionStore {
    fn record_session_available(&self) {
        if self.session_slot.is_none() && self.session_notify.is_none() {
            return;
        }
        let Ok(token) = random_session_handle() else {
            return;
        };
        if let Ok(mut cache) = CLIENT_SESSIONS.lock() {
            if cache.len() >= 256 {
                cache.pop_front();
            }
            cache.push_back((token.clone(), Arc::clone(&self.current)));
        }
        if let Some(slot) = &self.session_slot {
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(token.clone());
            }
        }
        if let Some(tx) = &self.session_notify {
            let _ = tx.send(token.clone());
        }
    }
}

impl ClientSessionStore for LexeClientSessionStore {
    fn set_kx_hint(&self, _server_name: ServerName<'static>, group: NamedGroup) {
        if let Ok(mut q) = self.current.queue.lock() {
            q.kx_hint = Some(group);
        }
    }

    fn kx_hint(&self, _server_name: &ServerName<'_>) -> Option<NamedGroup> {
        self.previous.as_ref()?.queue.lock().ok()?.kx_hint
    }

    fn set_tls12_session(&self, _server_name: ServerName<'static>, value: Tls12ClientSessionValue) {
        if let Ok(mut q) = self.current.queue.lock() {
            q.tls12 = Some(value);
        }
        self.record_session_available();
    }

    fn tls12_session(&self, _server_name: &ServerName<'_>) -> Option<Tls12ClientSessionValue> {
        self.previous.as_ref()?.queue.lock().ok()?.tls12.clone()
    }

    fn remove_tls12_session(&self, _server_name: &ServerName<'_>) {
        if let Some(previous) = &self.previous {
            if let Ok(mut q) = previous.queue.lock() {
                q.tls12 = None;
            }
        }
    }

    fn insert_tls13_ticket(
        &self,
        _server_name: ServerName<'static>,
        value: Tls13ClientSessionValue,
    ) {
        // A resumed connection refreshes the original session. Rustls
        // still consumes each underlying TLS 1.3 ticket at most once.
        let resumed = self.resumed.load(std::sync::atomic::Ordering::Acquire);
        let entry = if resumed {
            self.previous.as_ref().unwrap_or(&self.current)
        } else {
            &self.current
        };
        if let Ok(mut q) = entry.queue.lock() {
            if q.tls13.len() >= 8 {
                q.tls13.pop_front();
            }
            q.tls13.push_back(value);
        }
        if !resumed {
            self.record_session_available();
        }
    }

    fn take_tls13_ticket(&self, _server_name: &ServerName<'_>) -> Option<Tls13ClientSessionValue> {
        self.previous.as_ref()?.queue.lock().ok()?.tls13.pop_front()
    }
}

pub struct ServerSharedState {
    pub session_storage: Arc<dyn StoresServerSessions>,
    pub ticketer: Option<Arc<dyn ProducesTickets>>,
}

pub fn new_server_shared_state() -> Arc<ServerSharedState> {
    #[cfg(feature = "tls-graviola")]
    let ticketer = rustls_graviola::Ticketer::new().ok();
    #[cfg(feature = "tls-ring")]
    let ticketer = rustls::crypto::ring::Ticketer::new().ok();
    #[cfg(feature = "tls-aws-lc")]
    let ticketer = rustls::crypto::aws_lc_rs::Ticketer::new().ok();

    Arc::new(ServerSharedState {
        session_storage: ServerSessionMemoryCache::new(1024),
        ticketer,
    })
}

// Rustls owns encryption, rotation, and expiry of wire tickets. A Node
// ticket key identifies a process-local provider instance. Never reuse it
// across different client authentication policies or certificate chains.
#[derive(PartialEq, Eq)]
struct TicketPolicy {
    key_id: [u8; 32],
    scope: SessionScope,
    request_cert: bool,
    additional_chains: Vec<Vec<Vec<u8>>>,
    honor_cipher_order: bool,
}
type ServerSessionEntry = (TicketPolicy, Arc<ServerSharedState>);

pub(crate) fn random_ticket_keys() -> Result<[u8; 48], &'static str> {
    let mut keys = [0; 48];
    get_crypto_provider()
        .secure_random
        .fill(&mut keys)
        .map_err(|_| "could not allocate random ticket keys")?;
    Ok(keys)
}

pub(crate) fn scoped_server_state(
    context: &SecureContext,
    request_cert: bool,
    reject_unauthorized: bool,
    session_id: &str,
    keys: &[u8; 48],
    existing: Option<Arc<ServerSharedState>>,
) -> Arc<ServerSharedState> {
    use sha2::{Digest, Sha256};
    static CACHE: Lazy<Mutex<VecDeque<ServerSessionEntry>>> = Lazy::new(Mutex::default);
    let policy = TicketPolicy {
        key_id: Sha256::digest(keys).into(),
        scope: SessionScope::new(context, session_id.to_string(), None, reject_unauthorized),
        request_cert,
        additional_chains: context
            .additional_identities
            .iter()
            .map(|id| id.cert_chain.clone())
            .collect(),
        honor_cipher_order: context.honor_cipher_order,
    };
    let mut cache = CACHE.lock().unwrap();
    if let Some(index) = cache.iter().position(|(p, _)| p == &policy) {
        let entry = cache.remove(index).unwrap();
        let state = Arc::clone(&entry.1);
        cache.push_back(entry);
        return state;
    }
    let state = existing.unwrap_or_else(new_server_shared_state);
    if cache.len() >= 64 {
        cache.pop_front();
    }
    cache.push_back((policy, Arc::clone(&state)));
    state
}

pub fn build_client_config(
    context: &SecureContext,
    reject_unauthorized: bool,
    verify_record: Option<Arc<Mutex<VerifyRecord>>>,
) -> Result<ClientConfig, Box<dyn std::error::Error + Send + Sync>> {
    build_client_config_inner(context, reject_unauthorized, verify_record, None, None)
        .map(|(c, _)| c)
}

fn build_client_config_inner(
    context: &SecureContext,
    reject_unauthorized: bool,
    verify_record: Option<Arc<Mutex<VerifyRecord>>>,
    override_verifier: Option<Arc<dyn ServerCertVerifier>>,
    node_identity: Option<String>,
) -> Result<(ClientConfig, Arc<dyn ServerCertVerifier>), Box<dyn std::error::Error + Send + Sync>> {
    let provider = match context.ciphers.as_deref() {
        Some(ciphers) => provider_for_ciphers(ciphers, context.min_version, context.max_version)?,
        None => get_crypto_provider(),
    };
    let versions = rustls_protocol_versions(context.min_version, context.max_version);

    let verifier: Arc<dyn ServerCertVerifier> = if let Some(v) = override_verifier {
        v
    } else {
        let trust = TrustStore::from_context(context)?;

        let mut chain_verifier = ChainVerifier::new(provider.clone(), trust, false);
        chain_verifier.node_identity = node_identity;
        chain_verifier.schemes = super::signature_schemes(context.sigalgs.as_deref())?;
        if reject_unauthorized {
            Arc::new(chain_verifier)
        } else {
            let record = verify_record.ok_or("verify_record required in permissive mode")?;
            Arc::new(RecordingVerifier::new(chain_verifier, record))
        }
    };

    let mut config = if context.cert_chain.is_empty() {
        ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&versions)?
            .dangerous()
            .with_custom_certificate_verifier(Arc::clone(&verifier))
            .with_no_client_auth()
    } else {
        let certs = parse_cert_chain(&context.cert_chain)?;
        let key = parse_private_key(context.key.as_deref())?;
        let mut identity = rustls::sign::CertifiedKey::from_der(certs, key, &provider)?;
        if let Some(allowed) = super::signature_schemes(context.sigalgs.as_deref())? {
            identity.key = Arc::new(super::signatures::ClientSigningKey {
                key: identity.key,
                allowed,
            });
        }
        ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&versions)?
            .dangerous()
            .with_custom_certificate_verifier(Arc::clone(&verifier))
            .with_client_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(identity)))
    };

    if let Some(alpn) = &context.alpn_protocols {
        config.alpn_protocols = decode_alpn(alpn);
    }
    config.request_ocsp = context.request_ocsp;
    Ok((config, verifier))
}

pub fn build_server_config(
    context: &SecureContext,
    request_cert: bool,
    reject_unauthorized: bool,
    sni_registry: Arc<RwLock<SniRegistry>>,
    selected_local_cert: Arc<Mutex<Option<Vec<u8>>>>,
) -> Result<ServerConfig, Box<dyn std::error::Error + Send + Sync>> {
    let provider = match context.ciphers.as_deref() {
        Some(ciphers) => provider_for_ciphers(ciphers, context.min_version, context.max_version)?,
        None => get_crypto_provider(),
    };
    let versions = rustls_protocol_versions(context.min_version, context.max_version);
    let schemes = super::signature_schemes(context.sigalgs.as_deref())?;
    let resolver = Arc::new(SniResolver {
        registry: sni_registry,
        default: Arc::new(context.clone()),
        selected_local_cert,
    });
    let mut config = if request_cert {
        let trust = TrustStore::from_context(context)?;
        let subjects = trust.roots.subjects();
        let strict = if reject_unauthorized {
            Some(
                rustls::server::WebPkiClientVerifier::builder_with_provider(
                    trust.roots.into(),
                    provider.clone(),
                )
                .with_crls(context.crls.iter().cloned().map(Into::into))
                .enforce_revocation_expiration()
                .build()?,
            )
        } else {
            None
        };
        let client_verifier = Arc::new(ClientChainVerifier {
            provider: provider.clone(),
            subjects,
            strict,
            issuers: trust.intermediates,
            peer_pins: trust.peer_pins,
            schemes: schemes.clone(),
        });
        ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&versions)?
            .with_client_cert_verifier(client_verifier)
            .with_cert_resolver(resolver)
    } else {
        ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&versions)?
            .with_no_client_auth()
            .with_cert_resolver(resolver)
    };

    if let Some(alpn) = &context.alpn_protocols {
        config.alpn_protocols = decode_alpn(alpn);
    }

    config.signing_schemes = schemes;
    config.ignore_client_order = context.honor_cipher_order;
    Ok(config)
}

#[allow(clippy::too_many_arguments)]
pub fn build_server_config_with_options(
    context: &SecureContext,
    request_cert: bool,
    reject_unauthorized: bool,
    sni_registry: Arc<RwLock<SniRegistry>>,
    selected_local_cert: Arc<Mutex<Option<Vec<u8>>>>,
    server_state: Option<Arc<ServerSharedState>>,
    chosen_alpn: Option<Vec<u8>>,
    use_sni_resolver: bool,
) -> Result<ServerConfig, Box<dyn std::error::Error + Send + Sync>> {
    let registry = if use_sni_resolver {
        sni_registry
    } else {
        Arc::new(RwLock::new(SniRegistry::new()))
    };
    let mut config = build_server_config(
        context,
        request_cert,
        reject_unauthorized,
        registry,
        selected_local_cert,
    )?;
    if let Some(proto) = chosen_alpn {
        config.alpn_protocols = vec![proto];
    }
    if let Some(state) = server_state.filter(|_| context.crls.is_empty()) {
        config.session_storage = Arc::clone(&state.session_storage);
        if let Some(ticketer) = state.ticketer.as_ref().filter(|_| !context.no_ticket) {
            config.ticketer = Arc::clone(ticketer);
        }
    }
    Ok(config)
}

pub async fn connect<IO>(
    stream: IO,
    options: ConnectOptions,
) -> Result<ClientTlsStream<IO>, Box<dyn std::error::Error + Send + Sync>>
where
    IO: AsyncRead + AsyncWrite + Unpin + Send,
{
    connect_with_status(stream, options, None).await
}

pub(crate) async fn connect_with_status<IO>(
    stream: IO,
    options: ConnectOptions,
    status: Option<crate::transport::StatusSlot>,
) -> Result<ClientTlsStream<IO>, Box<dyn std::error::Error + Send + Sync>>
where
    IO: AsyncRead + AsyncWrite + Unpin + Send,
{
    let scope = SessionScope::from(&options);
    let previous = options
        .session
        .as_deref()
        .and_then(|token| lookup_client_session(token, &scope));
    // Rustls requires pointer equality on both identities for resumption.
    // A verifier retained in the cache cannot write to an earlier socket's
    // VerifyRecord. For reused verifiers, inspect the actual peer below.
    let cached = previous.is_some();
    let record = options
        .verify_record
        .as_ref()
        .map(|_| Arc::new(Mutex::new(VerifyRecord::default())));
    let (mut config, verifier) = build_client_config_inner(
        &options.context,
        options.reject_unauthorized,
        record.clone(),
        previous.as_ref().map(|entry| Arc::clone(&entry.verifier)),
        options
            .use_default_identity
            .then(|| options.identity_name.clone()),
    )?;
    if let Some(entry) = previous.as_ref() {
        config.client_auth_cert_resolver = Arc::clone(&entry.client_creds);
    }
    let current = Arc::new(ClientSession {
        scope,
        verifier,
        client_creds: Arc::clone(&config.client_auth_cert_resolver),
        queue: Mutex::new(ClientSessionQueue::default()),
    });
    let store = Arc::new(LexeClientSessionStore {
        previous,
        current,
        resumed: std::sync::atomic::AtomicBool::new(false),
        session_slot: options.session_slot.clone(),
        session_notify: options.session_notify,
    });
    config.resumption = Resumption::store(store.clone());
    if options.context.no_ticket {
        config.resumption = config
            .resumption
            .tls12_resumption(rustls::client::Tls12Resumption::SessionIdOnly);
    }
    config.enable_sni = options.sni_name.is_some();

    let connector = TlsConnector::from(Arc::new(config));
    let server_name = resolve_server_name(&options.identity_name, options.sni_name.as_deref())?;
    let connect = connector.connect_with(server_name.clone(), stream, move |connection| {
        if let Some(slot) = status {
            connection.on_certificate_status(move |response| {
                *slot.lock().unwrap() = Some(response.to_vec());
            });
        }
    });
    let stream = if let Some(timeout) = options.timeout {
        tokio::time::timeout(timeout, connect)
            .await
            .map_err(|_| "TLS handshake timeout")??
    } else {
        connect.await?
    };
    let (_, session) = stream.get_ref();
    let reused = session.handshake_kind() == Some(HandshakeKind::Resumed);
    store
        .resumed
        .store(reused, std::sync::atomic::Ordering::Release);
    if reused || (cached && !options.reject_unauthorized) {
        let trust = TrustStore::from_context(&options.context)?;
        let chain = ChainVerifier::new(get_crypto_provider(), trust, false);
        let (leaf, issuers) = session
            .peer_certificates()
            .and_then(|certs| certs.split_first())
            .ok_or("no peer certificate")?;
        let result = chain.verify_server_cert(leaf, issuers, &server_name, &[], UnixTime::now());
        if options.reject_unauthorized {
            result?;
        } else if let Some(verify) = options.verify_record {
            let mut rec = verify
                .lock()
                .map_err(|_| "TLS verification record unavailable")?;
            rec.ok = result.is_ok();
            rec.error = result.err().map(|e| e.to_string());
        }
    } else if let (Some(record), Some(dest)) = (record, options.verify_record) {
        let result = record
            .lock()
            .map_err(|_| "TLS verification record unavailable")?
            .clone();
        *dest
            .lock()
            .map_err(|_| "TLS verification record unavailable")? = result;
    }
    if let Some(slot) = options.session_slot {
        if let Ok(mut value) = slot.lock() {
            if reused {
                *value = options.session;
            } else if value.is_none() {
                // TLS 1.3 emits tickets after secureConnect. The handshake
                // snapshot is deliberately absent from the resumption cache.
                *value = Some(random_session_handle()?);
            }
        }
    }
    Ok(stream)
}

pub async fn accept<IO>(
    stream: IO,
    options: AcceptOptions,
) -> Result<ServerTlsStream<IO>, Box<dyn std::error::Error + Send + Sync>>
where
    IO: AsyncRead + AsyncWrite + Unpin + Send,
{
    let config = Arc::new(build_server_config_with_options(
        &options.context,
        options.request_cert,
        options.reject_unauthorized,
        options.sni_registry,
        options.selected_local_cert,
        options.server_state,
        options.chosen_alpn,
        true,
    )?);
    let acceptor = TlsAcceptor::from(config);
    let accept = acceptor.accept(stream);
    if let Some(timeout) = options.timeout {
        match tokio::time::timeout(timeout, accept).await {
            Ok(result) => Ok(result?),
            Err(_) => Err("TLS handshake timeout".into()),
        }
    } else {
        Ok(accept.await?)
    }
}

pub async fn accept_client_hello<IO>(
    stream: IO,
    timeout: Option<std::time::Duration>,
) -> Result<StartHandshake<IO>, Box<dyn std::error::Error + Send + Sync>>
where
    IO: AsyncRead + AsyncWrite + Unpin + Send,
{
    let lazy = LazyConfigAcceptor::new(rustls::server::Acceptor::default(), stream);
    if let Some(t) = timeout {
        match tokio::time::timeout(t, lazy).await {
            Ok(res) => Ok(res?),
            Err(_) => Err("TLS handshake timeout".into()),
        }
    } else {
        Ok(lazy.await?)
    }
}

pub async fn finish_lazy_accept<IO>(
    start: StartHandshake<IO>,
    options: AcceptOptions,
) -> Result<ServerTlsStream<IO>, Box<dyn std::error::Error + Send + Sync>>
where
    IO: AsyncRead + AsyncWrite + Unpin + Send,
{
    let config = Arc::new(build_server_config_with_options(
        &options.context,
        options.request_cert,
        options.reject_unauthorized,
        options.sni_registry,
        options.selected_local_cert,
        options.server_state,
        options.chosen_alpn,
        false,
    )?);
    let fut = start.into_stream(config);
    if let Some(t) = options.timeout {
        match tokio::time::timeout(t, fut).await {
            Ok(res) => Ok(res?),
            Err(_) => Err("TLS handshake timeout".into()),
        }
    } else {
        Ok(fut.await?)
    }
}

pub fn inspect_client_connection<IO>(
    stream: &ClientTlsStream<IO>,
    verify_record: Option<&Arc<Mutex<VerifyRecord>>>,
) -> TlsConnectionInfo {
    let (_, session) = stream.get_ref();
    let peer_certs: Vec<Vec<u8>> = session
        .peer_certificates()
        .map(|certs| certs.iter().map(|c| c.to_vec()).collect())
        .unwrap_or_default();
    let cipher = session
        .negotiated_cipher_suite()
        .map(|c| c.suite().as_str().unwrap_or("unknown").to_string());
    let protocol = session.protocol_version().map(|v| format!("{v:?}"));
    let alpn = session.alpn_protocol().map(|p| p.to_vec());
    let session_reused = session.handshake_kind() == Some(HandshakeKind::Resumed);

    let (chain_authorized, chain_error) = if let Some(record) = verify_record {
        if let Ok(rec) = record.lock() {
            (rec.ok, rec.error.clone())
        } else {
            (false, None)
        }
    } else {
        (true, None)
    };

    TlsConnectionInfo {
        protocol,
        cipher: cipher.as_deref().map(cipher_name),
        cipher_standard_name: cipher.as_deref().map(standard_name),
        alpn_protocol: alpn,
        chain_authorized,
        chain_error: chain_error.clone(),
        authorized: chain_authorized,
        authorization_error: chain_error,
        peer_certs,
        local_cert: None,
        client_servername: None,
        session_reused,
    }
}

pub fn server_alpn<IO>(stream: &ServerTlsStream<IO>) -> Option<&[u8]> {
    stream.get_ref().1.alpn_protocol()
}

pub fn inspect_server_connection<IO>(
    stream: &ServerTlsStream<IO>,
    request_cert: bool,
    reject_unauthorized: bool,
    context: &SecureContext,
    selected_local_cert: &Arc<Mutex<Option<Vec<u8>>>>,
) -> TlsConnectionInfo {
    let (_, session) = stream.get_ref();
    let peer_certs: Vec<Vec<u8>> = session
        .peer_certificates()
        .map(|certs| certs.iter().map(|c| c.to_vec()).collect())
        .unwrap_or_default();
    let cipher = session
        .negotiated_cipher_suite()
        .map(|c| c.suite().as_str().unwrap_or("unknown").to_string());
    let protocol = session.protocol_version().map(|v| format!("{v:?}"));
    let alpn = session.alpn_protocol().map(|p| p.to_vec());
    let session_reused = session.handshake_kind() == Some(HandshakeKind::Resumed);

    let (chain_authorized, chain_error) = if !request_cert {
        (false, None)
    } else if peer_certs.is_empty() {
        (false, Some("UNABLE_TO_GET_ISSUER_CERT".to_string()))
    } else if reject_unauthorized {
        // The mandatory verifier already checked this client chain.
        (true, None)
    } else {
        verify_peer_chain(&peer_certs, context, KeyUsage::client_auth())
    };

    TlsConnectionInfo {
        protocol,
        cipher: cipher.as_deref().map(cipher_name),
        cipher_standard_name: cipher.as_deref().map(standard_name),
        alpn_protocol: alpn,
        chain_authorized,
        chain_error: chain_error.clone(),
        authorized: chain_authorized,
        authorization_error: chain_error,
        peer_certs,
        local_cert: selected_local_cert
            .lock()
            .ok()
            .and_then(|slot| slot.clone()),
        client_servername: session.server_name().map(str::to_string),
        session_reused,
    }
}

pub fn extract_peer_chain_client<IO>(stream: &ClientTlsStream<IO>) -> Vec<Vec<u8>> {
    let (_, session) = stream.get_ref();
    session
        .peer_certificates()
        .map(|certs| certs.iter().map(|c| c.to_vec()).collect())
        .unwrap_or_default()
}

pub fn extract_peer_chain_server<IO>(stream: &ServerTlsStream<IO>) -> Vec<Vec<u8>> {
    let (_, session) = stream.get_ref();
    session
        .peer_certificates()
        .map(|certs| certs.iter().map(|c| c.to_vec()).collect())
        .unwrap_or_default()
}

fn standard_name(s: &str) -> String {
    s.replacen("TLS13_", "TLS_", 1)
}

fn cipher_name(s: &str) -> String {
    if !s.contains("_WITH_") {
        return standard_name(s);
    }
    s.trim_start_matches("TLS_")
        .replace("_WITH_", "_")
        .replace("AES_", "AES")
        .replace("CHACHA20_POLY1305_SHA256", "CHACHA20_POLY1305")
        .replace('_', "-")
}

pub fn supported_ciphers() -> Vec<String> {
    get_crypto_provider()
        .cipher_suites
        .iter()
        .filter_map(|c| c.suite().as_str())
        .map(cipher_name)
        .collect()
}

/// Node applies OpenSSL names to TLS 1.2 separately from the TLS 1.3
/// ciphersuites list. A recognized selector for a static RSA suite can
/// remove TLS 1.2 altogether, but it must never enable static RSA in Rustls.
/// An unknown selector, an empty set or an unusable version range is an error.
pub(crate) fn provider_for_ciphers(
    list: &str,
    min: crate::version::TlsVersion,
    max: crate::version::TlsVersion,
) -> Result<Arc<CryptoProvider>, String> {
    use crate::version::TlsVersion;
    use rustls::SupportedCipherSuite;

    let mut provider = get_crypto_provider();
    let mut selected = Vec::new();
    let mut excluded = Vec::new();
    let mut has_tls12 = false;
    let mut has_tls13 = false;
    for token in list.split(':').filter(|t| !t.is_empty()) {
        let (exclude, name) = match token.strip_prefix('!') {
            Some(t) => (true, t),
            None => (false, token),
        };
        let mut matched = false;
        for c in &provider.cipher_suites {
            let Some(s) = c.suite().as_str() else {
                continue;
            };
            if name != "DEFAULT" && name != s && name != standard_name(s) && name != cipher_name(s)
            {
                continue;
            }
            matched = true;
            if exclude {
                excluded.push(c.suite());
                selected.retain(|prev: &SupportedCipherSuite| prev.suite() != c.suite());
            } else {
                if matches!(c, SupportedCipherSuite::Tls13(_)) {
                    has_tls13 = true;
                } else {
                    has_tls12 = true;
                }
                if !excluded.contains(&c.suite())
                    && !selected.iter().any(|prev| prev.suite() == c.suite())
                {
                    selected.push(*c);
                }
            }
        }
        if !matched && !exclude {
            match name {
                "AES128-SHA" | "AES256-SHA" | "AES128-SHA256" | "AES256-SHA256"
                | "AES128-GCM-SHA256" | "AES256-GCM-SHA384" => has_tls12 = true,
                _ => return Err("no cipher match".into()),
            }
        }
    }
    if has_tls12 && !has_tls13 && max == TlsVersion::V1_3 {
        selected.extend(provider.cipher_suites.iter().copied().filter(|suite| {
            matches!(suite, SupportedCipherSuite::Tls13(_)) && !excluded.contains(&suite.suite())
        }));
    }
    selected.retain(|suite| {
        if matches!(suite, SupportedCipherSuite::Tls13(_)) {
            max == TlsVersion::V1_3
        } else {
            min == TlsVersion::V1_2
        }
    });
    if selected.is_empty() {
        return Err("no cipher match".into());
    }
    Arc::make_mut(&mut provider).cipher_suites = selected;
    Ok(provider)
}

#[cfg(feature = "tls-ring")]
pub(super) fn get_crypto_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

#[cfg(feature = "tls-aws-lc")]
pub(super) fn get_crypto_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

#[cfg(feature = "tls-graviola")]
pub(super) fn get_crypto_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls_graviola::default_provider())
}

fn parse_cert_chain(
    chain: &[Vec<u8>],
) -> Result<Vec<CertificateDer<'static>>, Box<dyn std::error::Error + Send + Sync>> {
    let der = pem_certs_to_der(chain)?;
    Ok(der.into_iter().map(CertificateDer::from).collect())
}

fn parse_private_key(
    key_pem: Option<&[u8]>,
) -> Result<PrivateKeyDer<'static>, Box<dyn std::error::Error + Send + Sync>> {
    let key_pem = key_pem.ok_or("private key required")?;
    if key_pem.starts_with(b"-----BEGIN ENCRYPTED") {
        return Err(crate::error::ERR_TLS_OPTION_NOT_SUPPORTED.into());
    }
    Ok(PrivateKeyDer::from_pem_slice(key_pem)?)
}

fn resolve_server_name(
    identity_name: &str,
    sni_name: Option<&str>,
) -> Result<ServerName<'static>, Box<dyn std::error::Error + Send + Sync>> {
    if let Some(sni) = sni_name {
        // Keep the original spelling as the peer identity. Service names
        // only differ in SNI syntax, not in chain or identity validation.
        return Ok(rustls::pki_types::DnsName::try_from_sni(sni)
            .map_err(|_| "invalid server name")?
            .to_owned()
            .into());
    }
    if let Ok(ip) = identity_name.parse::<IpAddr>() {
        return Ok(ServerName::IpAddress(ip.into()));
    }
    Ok(ServerName::try_from(identity_name)
        .map_err(|_| "invalid server name")?
        .to_owned())
}

fn build_certified_key(
    chain: &[Vec<u8>],
    key: Option<&[u8]>,
) -> Result<Arc<rustls::sign::CertifiedKey>, Box<dyn std::error::Error + Send + Sync>> {
    let certs = parse_cert_chain(chain)?;
    let key = parse_private_key(key)?;
    let provider = get_crypto_provider();
    let signing_key = provider.key_provider.load_private_key(key.clone_key())?;
    Ok(Arc::new(rustls::sign::CertifiedKey::new(
        certs,
        signing_key,
    )))
}

fn decode_alpn(buf: &[u8]) -> Vec<Vec<u8>> {
    let mut protocols = Vec::new();
    let mut pos = 0usize;
    while pos < buf.len() {
        let len = buf[pos] as usize;
        pos += 1;
        if pos + len > buf.len() {
            break;
        }
        protocols.push(buf[pos..pos + len].to_vec());
        pos += len;
    }
    protocols
}

fn revocation<'a>(
    crls: &'a [&'a webpki::CertRevocationList<'a>],
) -> Option<webpki::RevocationOptions<'a>> {
    // An empty list is the only configuration without revocation checking.
    webpki::RevocationOptionsBuilder::new(crls).ok().map(|b| {
        b.with_expiration_policy(webpki::ExpirationPolicy::Enforce)
            .build()
    })
}

fn verify_peer_chain(
    peer_certs: &[Vec<u8>],
    context: &SecureContext,
    key_usage: KeyUsage,
) -> (bool, Option<String>) {
    if peer_certs.is_empty() {
        return (false, Some("no peer certificate".to_string()));
    }

    let trust = match TrustStore::from_context(context) {
        Ok(store) => store,
        Err(err) => return (false, Some(err.to_string())),
    };

    let provider = get_crypto_provider();
    let end_entity = CertificateDer::from(peer_certs[0].clone());
    let end = match EndEntityCert::try_from(&end_entity) {
        Ok(end) => end,
        Err(err) => return (false, Some(err.to_string())),
    };

    if let Some(pin) = trust.peer_pins.iter().find(|pin| *pin == &end_entity) {
        return match end.verify_pinned_root(
            pin,
            provider.signature_verification_algorithms.all,
            UnixTime::now(),
            key_usage,
        ) {
            Ok(()) => (true, None),
            Err(e) => (false, Some(e.to_string())),
        };
    }
    let intermediates: Vec<CertificateDer<'_>> = peer_certs
        .iter()
        .skip(1)
        .map(|c| CertificateDer::from(c.as_slice()))
        .chain(trust.intermediates)
        .collect();

    let crls = trust.crls.iter().collect::<Vec<_>>();
    match end.verify_for_usage(
        provider.signature_verification_algorithms.all,
        &trust.roots.roots,
        &intermediates,
        UnixTime::now(),
        key_usage,
        revocation(&crls),
        None,
    ) {
        Ok(_) => (true, None),
        Err(err) => (false, Some(err.to_string())),
    }
}

#[derive(Debug)]
pub(crate) struct ChainVerifier {
    schemes: Option<Vec<SignatureScheme>>,
    provider: Arc<CryptoProvider>,
    trust: TrustStore,
    verify_hostname: bool,
    node_identity: Option<String>,
}

impl ChainVerifier {
    pub(crate) fn new(
        provider: Arc<CryptoProvider>,
        trust: TrustStore,
        verify_hostname: bool,
    ) -> Self {
        Self {
            provider,
            trust,
            verify_hostname,
            node_identity: None,
            schemes: None,
        }
    }
}

fn is_self_issued(der: &CertificateDer<'_>) -> bool {
    x509_parser::parse_x509_certificate(der.as_ref())
        .is_ok_and(|(_, cert)| cert.issuer() == cert.subject())
}

fn legacy_dns_identity(der: &CertificateDer<'_>, name: &ServerName<'_>, pinned: bool) -> bool {
    use x509_parser::prelude::{FromDer, X509Certificate, X509Version};
    let ServerName::DnsName(dns) = name else {
        return false;
    };
    let Ok(([], cert)) = X509Certificate::from_der(der.as_ref()) else {
        return false;
    };
    if cert.version() != X509Version::V1 && !pinned {
        return false;
    }
    if !matches!(cert.subject_alternative_name(), Ok(None)) {
        return false;
    }
    let mut names = cert.subject().iter_common_name();
    let Some(Ok(cn)) = names.next().map(|attr| attr.as_str()) else {
        return false;
    };
    names.next().is_none() && cn.eq_ignore_ascii_case(dns.as_ref())
}

#[derive(Debug)]
struct IdentityError {
    host: String,
    cert: crate::certificate::CertObject,
    reason: String,
}

impl std::fmt::Display for IdentityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}
impl std::error::Error for IdentityError {}

pub(crate) fn identity_exception(
    ctx: &rquickjs::Ctx<'_>,
    error: &(dyn std::error::Error + Send + Sync + 'static),
) -> Option<rquickjs::Error> {
    let error = if let Some(io) = error.downcast_ref::<std::io::Error>() {
        io.get_ref()?
    } else {
        error
    };
    let Error::Other(other) = error.downcast_ref::<Error>()? else {
        return None;
    };
    let e = other.0.downcast_ref::<IdentityError>()?;
    let exception = e
        .cert
        .to_js_object(ctx)
        .and_then(|cert| crate::error::cert_altname_invalid(ctx, &e.reason, &e.host, cert));
    Some(match exception {
        Ok(ex) => ex.throw(),
        Err(err) => err,
    })
}

impl ServerCertVerifier for ChainVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        _ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let end = EndEntityCert::try_from(end_entity).map_err(|e| Error::General(e.to_string()))?;
        let supplied;
        let chain = if self.trust.intermediates.is_empty() {
            intermediates
        } else {
            supplied = intermediates
                .iter()
                .chain(&self.trust.intermediates)
                .map(|der| CertificateDer::from(der.as_ref()))
                .collect::<Vec<_>>();
            &supplied
        };
        // Explicit peer pinning and delegated trust use separate policies.
        // A pinned root must prove its own signature with an allowed
        // algorithm. The handshake still verifies the peer's private key.
        let path = if let Some(pin) = self.trust.peer_pins.iter().find(|pin| *pin == end_entity) {
            end.verify_pinned_root(
                pin,
                self.provider.signature_verification_algorithms.all,
                now,
                KeyUsage::server_auth(),
            )
            .map_err(|e| Error::General(e.to_string()))?;
            None
        } else {
            let crls = self.trust.crls.iter().collect::<Vec<_>>();
            Some(
                end.verify_for_usage(
                    self.provider.signature_verification_algorithms.all,
                    &self.trust.roots.roots,
                    chain,
                    now,
                    KeyUsage::server_auth(),
                    revocation(&crls),
                    None,
                )
                .map_err(|e| match e {
                    webpki::Error::UnknownIssuer | webpki::Error::CaUsedAsEndEntity
                        if is_self_issued(end_entity) =>
                    {
                        Error::General("DEPTH_ZERO_SELF_SIGNED_CERT".into())
                    },
                    webpki::Error::UnknownIssuer | webpki::Error::UnsupportedCertVersion
                        if intermediates.last().is_some_and(is_self_issued) =>
                    {
                        Error::General("SELF_SIGNED_CERT_IN_CHAIN".into())
                    },
                    webpki::Error::UnknownIssuer if !self.trust.intermediates.is_empty() => {
                        Error::General("UNABLE_TO_GET_ISSUER_CERT".into())
                    },
                    webpki::Error::UnknownIssuer if !intermediates.is_empty() => {
                        Error::General("UNABLE_TO_GET_ISSUER_CERT_LOCALLY".into())
                    },
                    _ => Error::General(e.to_string()),
                })?,
            )
        };
        if let Some(host) = &self.node_identity {
            let cert = crate::certificate::parse_cert_der(end_entity).map_err(Error::General)?;
            if let Some(reason) = crate::identity::identity_error(host, &cert)
                .map_err(|e| Error::General(e.to_string()))?
            {
                return Err(Error::Other(rustls::OtherError(Arc::new(IdentityError {
                    host: host.clone(),
                    cert,
                    reason,
                }))));
            }
        }
        // Custom JS identity callbacks run after chain validation.
        // Direct HTTPS connections have no JS handshake callback.
        if self.verify_hostname {
            if let Err(error) = end.verify_is_valid_for_subject_name(server_name) {
                // v1 certificates have no subjectAltName extension. Only a
                // directly configured issuer can opt into a legacy DNS CN.
                // Do not apply this to system CAs, IPs, constrained roots,
                // delegated paths or any unpinned v3 leaf.
                let direct = path.as_ref().is_none_or(|path| {
                    self.trust.roots.roots[self.trust.builtin_roots..]
                        .iter()
                        .any(|root| std::ptr::eq(root, path.anchor()))
                        && path.anchor().name_constraints.is_none()
                        && path.intermediate_certificates().next().is_none()
                });
                if !direct || !legacy_dns_identity(end_entity, server_name, path.is_none()) {
                    return Err(Error::General(error.to_string()));
                }
            }
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        super::signatures::check(&self.schemes, dss)?;
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        super::signatures::check(&self.schemes, dss)?;
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes.clone().unwrap_or_else(|| {
            self.provider
                .signature_verification_algorithms
                .supported_schemes()
        })
    }
}

#[derive(Debug)]
struct ClientChainVerifier {
    schemes: Option<Vec<SignatureScheme>>,
    strict: Option<Arc<dyn ClientCertVerifier>>,
    peer_pins: Vec<CertificateDer<'static>>,
    issuers: Vec<CertificateDer<'static>>,
    provider: Arc<CryptoProvider>,
    subjects: Vec<DistinguishedName>,
}

impl ClientCertVerifier for ClientChainVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &self.subjects
    }

    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        self.strict.is_some()
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        let Some(strict) = &self.strict else {
            // Optional client authentication is reported after the handshake.
            return Ok(ClientCertVerified::assertion());
        };
        if let Some(pin) = self.peer_pins.iter().find(|pin| *pin == end_entity) {
            EndEntityCert::try_from(end_entity)
                .and_then(|end| {
                    end.verify_pinned_root(
                        pin,
                        self.provider.signature_verification_algorithms.all,
                        now,
                        KeyUsage::client_auth(),
                    )
                })
                .map_err(|e| Error::General(e.to_string()))?;
            return Ok(ClientCertVerified::assertion());
        }
        if self.issuers.is_empty() {
            return strict.verify_client_cert(end_entity, intermediates, now);
        }
        // Configured intermediates can complete an otherwise incomplete
        // chain. They do not become roots for the provider's path check.
        let chain = intermediates
            .iter()
            .chain(&self.issuers)
            .map(|cert| CertificateDer::from(cert.as_ref()))
            .collect::<Vec<_>>();
        strict.verify_client_cert(end_entity, &chain, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        super::signatures::check(&self.schemes, dss)?;
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        super::signatures::check(&self.schemes, dss)?;
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes.clone().unwrap_or_else(|| {
            self.provider
                .signature_verification_algorithms
                .supported_schemes()
        })
    }
}

#[derive(Debug)]
struct RecordingVerifier {
    inner: ChainVerifier,
    recorded: Arc<Mutex<VerifyRecord>>,
}

impl RecordingVerifier {
    fn new(inner: ChainVerifier, recorded: Arc<Mutex<VerifyRecord>>) -> Self {
        Self { inner, recorded }
    }
}

impl ServerCertVerifier for RecordingVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        match self
            .inner
            .verify_server_cert(end_entity, intermediates, server_name, ocsp, now)
        {
            Ok(assertion) => {
                if let Ok(mut rec) = self.recorded.lock() {
                    rec.ok = true;
                    rec.error = None;
                }
                Ok(assertion)
            },
            Err(e) => {
                let msg = e.to_string();
                if let Ok(mut rec) = self.recorded.lock() {
                    rec.ok = false;
                    rec.error = Some(msg);
                }
                Ok(ServerCertVerified::assertion())
            },
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

#[derive(Debug)]
struct SniResolver {
    registry: Arc<RwLock<SniRegistry>>,
    default: Arc<SecureContext>,
    selected_local_cert: Arc<Mutex<Option<Vec<u8>>>>,
}

impl ResolvesServerCert for SniResolver {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<rustls::sign::CertifiedKey>> {
        let context = client_hello
            .server_name()
            .and_then(|name| self.registry.read().ok()?.resolve(name))
            .unwrap_or_else(|| self.default.clone());
        let mut identity = select_identity(&context, &client_hello)?;
        if let Ok(mut selected) = self.selected_local_cert.lock() {
            *selected = identity.cert.first().map(|c| c.to_vec());
        }
        if let Some(status) = &context.stapled_ocsp {
            Arc::make_mut(&mut identity).ocsp = Some(status.clone());
        }
        Some(identity)
    }
}

pub(crate) fn select_identity(
    context: &SecureContext,
    client_hello: &ClientHello<'_>,
) -> Option<Arc<rustls::sign::CertifiedKey>> {
    let candidates = std::iter::once((&context.cert_chain, context.key.as_deref())).chain(
        context
            .additional_identities
            .iter()
            .map(|entry| (&entry.cert_chain, Some(entry.key.as_slice()))),
    );
    let supports_tls13 = client_hello
        .cipher_suites()
        .iter()
        .any(|s| s.as_str().is_some_and(|n| n.starts_with("TLS13_")));
    for (chain, key) in candidates {
        let Ok(identity) = build_certified_key(chain, key) else {
            continue;
        };
        if identity
            .key
            .choose_scheme(client_hello.signature_schemes())
            .is_none()
        {
            continue;
        }
        if !supports_tls13 {
            let needed = match identity.key.algorithm() {
                rustls::SignatureAlgorithm::ECDSA => "_ECDSA_WITH_",
                rustls::SignatureAlgorithm::RSA => "_RSA_WITH_",
                _ => continue,
            };
            if !client_hello
                .cipher_suites()
                .iter()
                .any(|s| s.as_str().is_some_and(|n| n.contains(needed)))
            {
                continue;
            }
        }
        return Some(identity);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::version::TlsVersion;

    #[test]
    fn tls12_selectors_never_broaden_the_allowed_tls12_suites() {
        use TlsVersion::{V1_2, V1_3};
        let only13 = provider_for_ciphers("AES256-SHA", V1_2, V1_3).unwrap();
        assert!(!only13.cipher_suites.is_empty());
        assert!(only13
            .cipher_suites
            .iter()
            .all(|s| matches!(s, rustls::SupportedCipherSuite::Tls13(_))));
        for invalid in [
            "",
            "AES256-SHA",
            "AES256-GCM-SHA384",
            "TLS_AES_128_GCM_SHA256",
        ] {
            assert!(provider_for_ciphers(invalid, V1_2, V1_2).is_err());
        }
        for invalid in [
            "",
            "bad-name",
            "aes256-sha",
            "ALL@SECLEVEL=0",
            "DEFAULT:!DEFAULT",
            "AECDH-NULL-SHA",
        ] {
            assert!(provider_for_ciphers(invalid, V1_2, V1_3).is_err());
        }
        let filtered =
            provider_for_ciphers("AES256-SHA:TLS_AES_128_GCM_SHA256", V1_2, V1_3).unwrap();
        assert_eq!(filtered.cipher_suites.len(), 1);
        assert_eq!(
            filtered.cipher_suites[0].suite(),
            rustls::CipherSuite::TLS13_AES_128_GCM_SHA256
        );
    }

    #[test]
    fn numeric_service_labels_are_distinct_from_addresses() {
        use rustls::pki_types::DnsName;
        assert!(DnsName::try_from("shard.0").is_err());
        assert_eq!(
            resolve_server_name("shard.0", Some("shard.0"))
                .unwrap()
                .to_str(),
            "shard.0"
        );
        for name in [
            "0", "0.0.0.0", "127.1", "0x7f.1", "-name.5", "bad..4", "bad.3.", "a\0.1",
        ] {
            assert!(DnsName::try_from_sni(name).is_err(), "{name}");
        }
    }

    const PIN: &[u8] = include_bytes!("../../../../libs/lexe_test_tls/data/revocation-ca.pem");
    const LEAF: &[u8] = include_bytes!("../../../../libs/lexe_test_tls/data/revocation-leaf.pem");

    fn verify_local(
        root: &[u8],
        peer: &CertificateDer<'_>,
        dns: &'static str,
        instant: i64,
        crl: Option<Vec<u8>>,
    ) -> Result<ServerCertVerified, Error> {
        let context = SecureContext::from_options(&crate::options::TlsOptions {
            ca: Some(vec![root.to_vec()]),
            crls: crl.into_iter().collect(),
            ..Default::default()
        })
        .unwrap();
        let trust = TrustStore::from_context(&context).unwrap();
        let verifier = ChainVerifier::new(get_crypto_provider(), trust, true);
        let now = UnixTime::since_unix_epoch(std::time::Duration::from_secs(instant as u64));
        verifier.verify_server_cert(peer, &[], &ServerName::try_from(dns).unwrap(), &[], now)
    }

    #[test]
    fn directly_trusted_identity_still_checks_signature_time_usage_and_name() {
        let cert = CertificateDer::from_pem_slice(PIN).unwrap();
        let (_, parsed) = x509_parser::parse_x509_certificate(&cert).unwrap();
        let issued = parsed.validity().not_before.timestamp();
        let expiry = parsed.validity().not_after.timestamp();
        let dns = "pin.localhost";
        let now = issued + 3600;
        assert!(verify_local(PIN, &cert, dns, now, None).is_ok());
        assert!(verify_local(PIN, &cert, "wrong.localhost", now, None).is_err());
        assert!(verify_local(PIN, &cert, dns, issued - 1, None).is_err());
        assert!(verify_local(PIN, &cert, dns, expiry + 1, None).is_err());
        assert!(verify_local(LEAF, &cert, dns, now, None).is_err());
        let end = EndEntityCert::try_from(&cert).unwrap();
        assert!(end
            .verify_pinned_root(
                &cert,
                get_crypto_provider().signature_verification_algorithms.all,
                UnixTime::since_unix_epoch(std::time::Duration::from_secs(now as u64)),
                KeyUsage::client_auth()
            )
            .is_err());
        let mut damaged = cert.as_ref().to_vec();
        *damaged.last_mut().unwrap() ^= 1;
        let untrusted = crate::pem::der_to_pem("CERTIFICATE", &damaged);
        // Even an exact byte match cannot authorize an invalid self-signature.
        assert!(verify_local(&untrusted, &CertificateDer::from(damaged), dns, now, None).is_err());
    }

    #[test]
    fn revocation_checks_serial_signature_and_expiry() {
        use crate::root_ca::parse_crl;
        let cert = CertificateDer::from_pem_slice(LEAF).unwrap();
        let (_, parsed) = x509_parser::parse_x509_certificate(&cert).unwrap();
        let issued = parsed.validity().not_before.timestamp();
        let now = issued + 3600;
        let check = |crl, at| verify_local(PIN, &cert, "rev.localhost", at, Some(crl));
        let mut valid = parse_crl(include_bytes!(
            "../../../../libs/lexe_test_tls/data/revocation-clean.crl"
        ))
        .unwrap();
        assert!(check(valid.clone(), now).is_ok());
        assert!(check(valid.clone(), issued + 367 * 86400)
            .unwrap_err()
            .to_string()
            .contains("CrlExpired"));
        *valid.last_mut().unwrap() ^= 1;
        assert!(check(valid, now).is_err());
        for pem in [
            include_bytes!("../../../../libs/lexe_test_tls/data/revocation-revoked.crl").as_slice(),
            include_bytes!("../../../../libs/lexe_test_tls/data/revocation-v2.crl").as_slice(),
        ] {
            let revoked = parse_crl(pem).unwrap();
            assert!(check(revoked, now)
                .unwrap_err()
                .to_string()
                .contains("CertRevoked"));
        }
        assert!(parse_crl(PIN).is_err());
    }

    #[test]
    fn v1_identity_requires_a_valid_signature_explicit_root_and_exact_name() {
        use rustls::pki_types::pem::PemObject;
        let ca = include_bytes!("../../../../libs/lexe_test_tls/data/v1_root.pem").to_vec();
        let other = include_bytes!("../../../../libs/lexe_test_tls/data/root.pem").to_vec();
        let cert = CertificateDer::from_pem_slice(include_bytes!(
            "../../../../libs/lexe_test_tls/data/v1_leaf.pem"
        ))
        .unwrap();
        let (_, parsed) = x509_parser::parse_x509_certificate(cert.as_ref()).unwrap();
        let issued = parsed.validity().not_before.timestamp() as u64;
        let now = UnixTime::since_unix_epoch(std::time::Duration::from_secs(issued + 3600));
        let verify =
            |der: &CertificateDer<'_>, name: &'static str, root: &[u8], builtin: bool, time| {
                let mut trust = load_rustls_trust(Some(&[root.to_vec()]), false).unwrap();
                if builtin {
                    trust.builtin_roots = trust.roots.len();
                }
                let verifier = ChainVerifier::new(get_crypto_provider(), trust, true);
                let name = ServerName::try_from(name).unwrap();
                verifier
                    .verify_server_cert(der, &[], &name, &[], time)
                    .is_ok()
            };
        let dns = "legacy.localhost";
        assert!(verify(&cert, dns, &ca, false, now));
        assert!(!verify(&cert, dns, &other, false, now));
        assert!(!verify(&cert, dns, &ca, true, now));
        assert!(!verify(&cert, "wrong.localhost", &ca, false, now));
        assert!(!verify(&cert, "127.0.0.1", &ca, false, now));
        let before = UnixTime::since_unix_epoch(std::time::Duration::from_secs(issued - 1));
        assert!(!verify(&cert, dns, &ca, false, before));
        let mut corrupt = cert.to_vec();
        *corrupt.last_mut().unwrap() ^= 1;
        assert!(!verify(
            &CertificateDer::from(corrupt),
            dns,
            &ca,
            false,
            now
        ));
    }

    #[test]
    fn decode_alpn_wire_format() {
        let decoded = decode_alpn(b"\x02h2\x08http/1.1");
        assert_eq!(decoded, vec![b"h2".to_vec(), b"http/1.1".to_vec()]);
    }

    #[test]
    fn build_client_config_default() {
        let ctx = SecureContext {
            crls: Vec::new(),
            additional_ca: Vec::new(),
            ca: None,
            allow_partial_trust_chain: false,
            cert_chain: Vec::new(),
            key: None,
            passphrase: None,
            additional_identities: Vec::new(),
            ciphers: None,
            honor_cipher_order: true,
            no_ticket: false,
            request_ocsp: false,
            stapled_ocsp: None,
            sigalgs: None,
            min_version: TlsVersion::V1_2,
            max_version: TlsVersion::V1_3,
            alpn_protocols: None,
        };
        assert!(build_client_config(&ctx, true, None).is_ok());
    }

    #[tokio::test]
    async fn tls13_session_resumption_works() {
        let root_pem = include_bytes!("../../../../libs/lexe_test_tls/data/root.pem").to_vec();
        let cert_pem = include_bytes!("../../../../libs/lexe_test_tls/data/server.pem").to_vec();
        let key_pem = include_bytes!("../../../../libs/lexe_test_tls/data/server.key").to_vec();

        let server_ctx = SecureContext {
            crls: Vec::new(),
            additional_ca: Vec::new(),
            ca: None,
            allow_partial_trust_chain: false,
            cert_chain: vec![cert_pem],
            key: Some(key_pem),
            passphrase: None,
            additional_identities: Vec::new(),
            ciphers: None,
            honor_cipher_order: true,
            no_ticket: false,
            request_ocsp: false,
            stapled_ocsp: None,
            sigalgs: None,
            min_version: TlsVersion::V1_2,
            max_version: TlsVersion::V1_3,
            alpn_protocols: None,
        };
        let client_ctx = SecureContext {
            crls: Vec::new(),
            additional_ca: Vec::new(),
            ca: Some(vec![root_pem]),
            allow_partial_trust_chain: false,
            cert_chain: Vec::new(),
            key: None,
            passphrase: None,
            additional_identities: Vec::new(),
            ciphers: None,
            honor_cipher_order: true,
            no_ticket: false,
            request_ocsp: false,
            stapled_ocsp: None,
            sigalgs: None,
            min_version: TlsVersion::V1_2,
            max_version: TlsVersion::V1_3,
            alpn_protocols: None,
        };

        let server_state = new_server_shared_state();
        assert!(server_state.ticketer.is_some(), "ticketer must be Some");
        let sni_registry = Arc::new(RwLock::new(SniRegistry::new()));
        let selected_local_cert = Arc::new(Mutex::new(None));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let srv_state = Arc::clone(&server_state);
        let srv_ctx = server_ctx.clone();
        let srv_sni = Arc::clone(&sni_registry);
        let srv_sel = Arc::clone(&selected_local_cert);
        let server_task = tokio::spawn(async move {
            let mut results = Vec::new();
            for _ in 0..2 {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut stream = accept(
                    tcp,
                    AcceptOptions {
                        context: srv_ctx.clone(),
                        request_cert: false,
                        reject_unauthorized: true,
                        timeout: None,
                        sni_registry: Arc::clone(&srv_sni),
                        selected_local_cert: Arc::clone(&srv_sel),
                        server_state: Some(Arc::clone(&srv_state)),
                        chosen_alpn: None,
                    },
                )
                .await
                .unwrap();
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                results.push(stream.get_ref().1.handshake_kind());
                let mut buf = [0u8; 4];
                let _ = stream.read(&mut buf).await;
                let _ = stream.write_all(b"pong").await;
                let _ = stream.shutdown().await;
            }
            results
        });

        let session_slot = Arc::new(Mutex::new(None));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let tcp1 = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut s1 = connect(
            tcp1,
            ConnectOptions {
                context: client_ctx.clone(),
                use_default_identity: true,
                identity_name: "localhost".to_string(),
                sni_name: Some("localhost".to_string()),
                reject_unauthorized: true,
                timeout: None,
                verify_record: None,
                session: None,
                session_slot: Some(Arc::clone(&session_slot)),
                session_notify: Some(tx),
            },
        )
        .await
        .unwrap();
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        s1.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        let _ = s1.read_exact(&mut buf).await;
        let token = rx.recv().await.unwrap();
        drop(s1);

        let tcp2 = tokio::net::TcpStream::connect(addr).await.unwrap();
        let mut s2 = connect(
            tcp2,
            ConnectOptions {
                context: client_ctx,
                use_default_identity: true,
                identity_name: "localhost".to_string(),
                sni_name: Some("localhost".to_string()),
                reject_unauthorized: true,
                timeout: None,
                verify_record: None,
                session: Some(token),
                session_slot: None,
                session_notify: None,
            },
        )
        .await
        .unwrap();
        s2.write_all(b"ping").await.unwrap();
        let _ = s2.read_exact(&mut buf).await;
        let client_hk2 = s2.get_ref().1.handshake_kind();
        let server_results = server_task.await.unwrap();
        assert_eq!(
            client_hk2,
            Some(HandshakeKind::Resumed),
            "server_results={server_results:?}"
        );
    }
}
