// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use lexe_events::{Emitter, EventEmitter};
use lexe_net::Socket as NetSocket;
use lexe_utils::module::{export_default, ModuleInfo};
use rquickjs::{
    module::{Declarations, Exports, ModuleDef},
    prelude::Func,
    Class, Ctx, Exception, Function, IntoJs, Object, Result, Undefined, Value,
};

use crate::alpn::convert_alpn_protocols_export;
use crate::backend::supported_ciphers;
use crate::client::connect;
use crate::identity::check_server_identity;
use crate::secure_context::{create_js_secure_context, JsSecureContext};
use crate::server::Server;
use crate::tls_socket::TlsSocket;

const CLIENT_RENEG_LIMIT: i32 = 3;
const CLIENT_RENEG_WINDOW: i32 = 600;
const DEFAULT_ECDH_CURVE: &str = "auto";

/// JS implementation of `tls.TLSSocket`.
///
/// Extends the JS `net.Socket` class, so:
///   `s instanceof tls.TLSSocket` — true
///   `s instanceof net.Socket`    — true
///   `s instanceof stream.Duplex` — true
///
/// The native `TlsSocket` is only the backend (`_handle`), exactly like
/// `net.Socket`. `allowHalfOpen` is permanently true on the native side: TLS
/// ends one direction at a time (`close_notify`), so the native read loop must
/// never shut the write half. The user-visible behaviour is decided here, in
/// `writeAfterFIN`.
const TLS_SOCKET_GLUE_JS: &str = include_str!("tls_socket.js");

/// Resolve the JS `net.Socket` class emitted by the net module.
///
/// The tls module can be evaluated before `node:net` is imported, so pull it in
/// on demand; the net module publishes the class on the global it always sets.
fn require_net_socket_class<'js>(ctx: &Ctx<'js>) -> Result<Value<'js>> {
    let existing: Value = ctx.globals().get("__lexeNetSocketClass")?;
    if existing.is_function() {
        return Ok(existing);
    }
    ctx.eval::<(), _>(r#"require("node:net")"#)?;
    ctx.globals().get("__lexeNetSocketClass")
}

fn link_prototypes<'js>(ctx: &Ctx<'js>, _default: &Object<'js>) -> Result<()> {
    if let (Some(tls_proto), Some(net_proto)) = (
        Class::<TlsSocket>::prototype(ctx)?,
        Class::<NetSocket>::prototype(ctx)?,
    ) {
        // The TCP fast path is only valid for native net.Socket handles.
        // TLS writes remain in flight until the encrypted writer completes.
        tls_proto.set("tryWrite", Undefined)?;
        tls_proto.set_prototype(Some(&net_proto))?;
    }
    Ok(())
}

fn default_ciphers() -> String {
    lexe_utils::crypto_constants::selected_ciphers()
        .map(str::to_owned)
        .unwrap_or_else(|| supported_ciphers().join(":"))
}

fn check_server_identity_export<'js>(
    ctx: Ctx<'js>,
    hostname: String,
    cert: Object<'js>,
) -> Result<Value<'js>> {
    let cert_obj = crate::certificate::cert_object_from_js(&ctx, &cert)
        .map_err(|e| Exception::throw_message(&ctx, &e))?;
    match check_server_identity(&ctx, &hostname, &cert_obj)? {
        Some(err) => Ok(err),
        None => Undefined.into_js(&ctx),
    }
}

pub struct TlsModule;

impl ModuleDef for TlsModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare("connect")?;
        declare.declare("createServer")?;
        declare.declare("createSecureContext")?;
        declare.declare("checkServerIdentity")?;
        declare.declare("getCiphers")?;
        declare.declare("getCACertificates")?;
        declare.declare("rootCertificates")?;
        declare.declare("convertALPNProtocols")?;
        declare.declare("CLIENT_RENEG_LIMIT")?;
        declare.declare("CLIENT_RENEG_WINDOW")?;
        declare.declare("DEFAULT_CIPHERS")?;
        declare.declare("DEFAULT_ECDH_CURVE")?;
        declare.declare("DEFAULT_MIN_VERSION")?;
        declare.declare("DEFAULT_MAX_VERSION")?;
        declare.declare("TLSSocket")?;
        declare.declare("Server")?;
        declare.declare("SecureContext")?;
        declare.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        export_default(ctx, exports, |default| {
            Class::<JsSecureContext>::define(default)?;
            Class::<TlsSocket>::define(default)?;
            Class::<Server>::define(default)?;
            #[cfg(all(
                unix,
                any(feature = "tls-ring", feature = "tls-aws-lc", feature = "tls-graviola")
            ))]
            {
                let ctor: Function = default.get("Server")?;
                ctor.set(
                    "_clusterPool",
                    Function::new(ctx.clone(), crate::cluster::pool)?,
                )?;
                if let Some(proto) = Class::<Server>::prototype(ctx)? {
                    proto.set(
                        "_clusterSessions",
                        Function::new(
                            ctx.clone(),
                            |this: rquickjs::prelude::This<Class<'js, Server<'js>>>,
                             ctx: Ctx<'js>,
                             fd: i32| {
                                this.borrow_mut().cluster_sessions(ctx, fd)
                            },
                        )?,
                    )?;
                }
            }

            if Class::<EventEmitter>::prototype(ctx)?.is_some() {
                TlsSocket::add_event_emitter_prototype(ctx)?;
            }

            if Class::<NetSocket>::prototype(ctx)?.is_some() {
                link_prototypes(ctx, default)?;
            }

            // `tls.TLSSocket` is a JS class extending `net.Socket` so that
            // `instanceof tls.TLSSocket`, `instanceof net.Socket` and
            // `instanceof stream.Duplex` all hold. The native `TlsSocket` is
            // only its `_handle`; the Duplex owns flowing and backpressure.
            let tls_handle_ctor = Function::new(ctx.clone(), TlsSocket::handle_factory)?;
            let glue: Object = ctx.eval(TLS_SOCKET_GLUE_JS)?;
            let build = glue.get::<_, Function>("build")?;
            let net_socket_class: Value = require_net_socket_class(ctx)?;
            let tls_class: Function = build.call((
                tls_handle_ctor,
                net_socket_class,
                lexe_utils::error::validators(ctx)?,
                lexe_process::has_exec_flag("--trace-tls"),
            ))?;
            default.set("TLSSocket", tls_class.clone())?;
            ctx.globals().prop(
                "__lexeTlsSocketClass",
                rquickjs::object::Property::from(tls_class.clone())
                    .configurable()
                    .writable(),
            )?;

            default.set("connect", Func::from(connect))?;
            default.set(
                "createSecureContext",
                Func::from(|ctx: Ctx<'js>, options: Value<'js>| {
                    create_js_secure_context(&ctx, options)
                }),
            )?;
            default.set(
                "checkServerIdentity",
                Func::from(check_server_identity_export),
            )?;
            default.set(
                "getCiphers",
                Func::from(|_ctx: Ctx<'js>| {
                    let mut names = supported_ciphers()
                        .into_iter()
                        .map(|s| s.to_ascii_lowercase())
                        .collect::<Vec<_>>();
                    names.sort_unstable();
                    names.dedup();
                    names
                }),
            )?;
            default.set(
                "getCACertificates",
                Func::from(
                    |ctx: Ctx<'js>, kind: rquickjs::function::Opt<String>| -> Result<Vec<String>> {
                        let k = kind.0.as_deref().unwrap_or("default");
                        crate::root_ca::get_ca_certificates(k)
                            .map_err(|e| crate::error::throw_invalid_arg_value(&ctx, "type", &e))
                    },
                ),
            )?;
            default.set(
                "convertALPNProtocols",
                Func::from(|ctx: Ctx<'js>, protocols: Value<'js>, out: Object<'js>| {
                    convert_alpn_protocols_export(&ctx, protocols, &out)
                }),
            )?;

            default.set("CLIENT_RENEG_LIMIT", CLIENT_RENEG_LIMIT)?;
            default.set("CLIENT_RENEG_WINDOW", CLIENT_RENEG_WINDOW)?;
            default.set("DEFAULT_CIPHERS", default_ciphers())?;
            default.set("DEFAULT_ECDH_CURVE", DEFAULT_ECDH_CURVE)?;
            let (min, max) = crate::version::default_versions();
            default.set("DEFAULT_MIN_VERSION", min.as_str())?;
            default.set("DEFAULT_MAX_VERSION", max.as_str())?;

            let install: Function = ctx.eval(include_str!("tls.js"))?;
            install.call::<_, ()>((default.clone(), lexe_utils::error::validators(ctx)?))?;
            Ok(())
        })?;
        Ok(())
    }
}

impl From<TlsModule> for ModuleInfo<TlsModule> {
    fn from(val: TlsModule) -> Self {
        ModuleInfo {
            name: "tls",
            module: val,
        }
    }
}
