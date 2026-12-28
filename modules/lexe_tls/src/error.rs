// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use rquickjs::{Ctx, Exception, Object, Result, Value};

pub const ERR_TLS_OPTION_NOT_SUPPORTED: &str = "ERR_TLS_OPTION_NOT_SUPPORTED";
pub const ERR_TLS_CERT_ALTNAME_INVALID: &str = "ERR_TLS_CERT_ALTNAME_INVALID";
pub const ERR_TLS_CERT_ALTNAME_FORMAT: &str = "ERR_TLS_CERT_ALTNAME_FORMAT";
pub const ERR_INVALID_ARG_VALUE: &str = "ERR_INVALID_ARG_VALUE";

/// Create a Node-style Error object with a `.code` property.
pub fn tls_error<'js>(
    ctx: &Ctx<'js>,
    code: &str,
    message: &str,
    extra: &[(&str, Value<'js>)],
) -> Result<Exception<'js>> {
    let exception = Exception::from_message(ctx.clone(), message)?;
    let obj = exception.as_object();
    obj.set("code", code)?;
    if let Some(reason) = code.strip_prefix("ERR_SSL_") {
        obj.set("library", "SSL routines")?;
        obj.set("reason", reason.replace('_', " ").to_ascii_lowercase())?;
    }
    for (key, value) in extra {
        obj.set(*key, value.clone())?;
    }
    Ok(exception)
}

pub fn throw_tls_error<'js>(
    ctx: &Ctx<'js>,
    code: &str,
    message: &str,
    extra: &[(&str, Value<'js>)],
) -> rquickjs::Error {
    match tls_error(ctx, code, message, extra) {
        Ok(exception) => exception.throw(),
        Err(error) => error,
    }
}

pub fn throw_option_not_supported(ctx: &Ctx<'_>, option: &str) -> rquickjs::Error {
    throw_tls_error(
        ctx,
        ERR_TLS_OPTION_NOT_SUPPORTED,
        &format!("The {option} option is not supported"),
        &[],
    )
}

pub fn throw_invalid_arg_value(ctx: &Ctx<'_>, name: &str, value: &str) -> rquickjs::Error {
    throw_tls_error(
        ctx,
        ERR_INVALID_ARG_VALUE,
        &format!("The property '{name}' {value}"),
        &[],
    )
}

pub fn cert_altname_invalid<'js>(
    ctx: &Ctx<'js>,
    reason: &str,
    host: &str,
    cert: Object<'js>,
) -> Result<Exception<'js>> {
    tls_error(
        ctx,
        ERR_TLS_CERT_ALTNAME_INVALID,
        &format!("Hostname/IP does not match certificate's altnames: {reason}"),
        &[
            ("reason", reason.into_js(ctx)?),
            ("host", host.into_js(ctx)?),
            ("cert", cert.into_js(ctx)?),
        ],
    )
}

use rquickjs::IntoJs;

/// Normalize provider diagnostics before exposing them on an Error or on
/// TLSSocket.authorizationError after an explicitly permissive connection.
pub(crate) fn client_error_code(error: &str) -> Option<&'static str> {
    let lower = error.to_ascii_lowercase();
    for (text, code) in [
        ("depth_zero_self_signed_cert", "DEPTH_ZERO_SELF_SIGNED_CERT"),
        ("self_signed_cert_in_chain", "SELF_SIGNED_CERT_IN_CHAIN"),
        (
            "unable_to_get_issuer_cert_locally",
            "UNABLE_TO_GET_ISSUER_CERT_LOCALLY",
        ),
        ("unable_to_get_issuer_cert", "UNABLE_TO_GET_ISSUER_CERT"),
        (
            "unable to get issuer certificate",
            "UNABLE_TO_GET_ISSUER_CERT",
        ),
        ("unknownissuer", "UNABLE_TO_VERIFY_LEAF_SIGNATURE"),
        ("unknown issuer", "UNABLE_TO_VERIFY_LEAF_SIGNATURE"),
        ("causedasendentity", "DEPTH_ZERO_SELF_SIGNED_CERT"),
        ("recordoverflow", "ERR_SSL_TLSV1_ALERT_RECORD_OVERFLOW"),
        ("receivedoversizedrecord", "ERR_SSL_PACKET_LENGTH_TOO_LONG"),
        ("messagetoolarge", "ERR_SSL_PACKET_LENGTH_TOO_LONG"),
        (
            "peer sent excess record size",
            "ERR_SSL_PACKET_LENGTH_TOO_LONG",
        ),
        ("oversized frame", "ERR_SSL_PACKET_LENGTH_TOO_LONG"),
        ("certnotvalidyet", "CERT_NOT_YET_VALID"),
        ("certrevoked", "CERT_REVOKED"),
        ("crlexpired", "CRL_HAS_EXPIRED"),
        ("unknownrevocationstatus", "UNABLE_TO_GET_CRL"),
        ("certexpired", "CERT_HAS_EXPIRED"),
        ("notvalidforname", "ERR_TLS_CERT_ALTNAME_INVALID"),
        (
            "noapplicationprotocol",
            "ERR_SSL_TLSV1_ALERT_NO_APPLICATION_PROTOCOL",
        ),
        (
            "certificaterequired",
            "ERR_SSL_TLSV13_ALERT_CERTIFICATE_REQUIRED",
        ),
        (
            // rustls sends this alert when a server cannot resolve a certificate.
            "received fatal alert: accessdenied",
            "ERR_SSL_SSL/TLS_ALERT_HANDSHAKE_FAILURE",
        ),
        (
            "handshakefailure",
            "ERR_SSL_SSL/TLS_ALERT_HANDSHAKE_FAILURE",
        ),
        ("decodeerror", "ERR_SSL_TLSV1_ALERT_DECODE_ERROR"),
        ("illegalparameter", "ERR_SSL_TLSV1_ALERT_ILLEGAL_PARAMETER"),
        (
            "unexpectedmessage",
            "ERR_SSL_SSLV3_ALERT_UNEXPECTED_MESSAGE",
        ),
        ("protocolversion", "ERR_SSL_TLSV1_ALERT_PROTOCOL_VERSION"),
        ("invalidcontenttype", "ERR_SSL_WRONG_VERSION_NUMBER"),
        ("invalidrecord", "ERR_SSL_WRONG_VERSION_NUMBER"),
        ("handshake timeout", "ERR_TLS_HANDSHAKE_TIMEOUT"),
        ("handshake eof", "ECONNRESET"),
        ("unexpected end of file", "ECONNRESET"),
        ("unexpected eof", "ECONNRESET"),
        ("connection reset", "ECONNRESET"),
        ("broken pipe", "ECONNRESET"),
        ("close_notify", "ECONNRESET"),
    ] {
        if lower.contains(text) {
            return Some(code);
        }
    }
    None
}

pub(crate) fn server_error_code(error: &str) -> Option<&'static str> {
    let lower = error.to_ascii_lowercase();
    for (text, code) in [
        (
            "no server certificate chain resolved",
            "ERR_SSL_NO_SUITABLE_SIGNATURE_ALGORITHM",
        ),
        (
            "peer sent no certificates",
            "ERR_SSL_PEER_DID_NOT_RETURN_A_CERTIFICATE",
        ),
        (
            "nocertificatespresented",
            "ERR_SSL_PEER_DID_NOT_RETURN_A_CERTIFICATE",
        ),
        ("invalid sni context", "ERR_TLS_INVALID_SNI_CONTEXT"),
        (
            "nosignatureschemesincommon",
            "ERR_SSL_NO_SHARED_SIGNATURE_ALGORITHMS",
        ),
        (
            "no server certificate",
            "ERR_SSL_NO_SUITABLE_SIGNATURE_ALGORITHM",
        ),
        ("no application protocol", "ERR_SSL_NO_APPLICATION_PROTOCOL"),
        (
            "application protocol negotiation",
            "ERR_SSL_NO_APPLICATION_PROTOCOL",
        ),
        ("no cipher", "ERR_SSL_NO_SHARED_CIPHER"),
        ("nociphersuitesincommon", "ERR_SSL_NO_SHARED_CIPHER"),
        // A server rejecting an untrusted client closes the connection
        // after Certificate. Keep the client-side issuer codes separate.
        ("unknownissuer", "ECONNRESET"),
        ("unknown issuer", "ECONNRESET"),
        ("invalid certificate", "ERR_SSL_CERTIFICATE_VERIFY_FAILED"),
        ("unknownca", "ERR_SSL_TLSV1_ALERT_UNKNOWN_CA"),
        ("badcertificate", "ERR_SSL_SSLV3_ALERT_BAD_CERTIFICATE"),
        ("peer is incompatible", "ERR_SSL_UNSUPPORTED_PROTOCOL"),
    ] {
        if lower.contains(text) {
            return Some(code);
        }
    }
    client_error_code(error)
}
