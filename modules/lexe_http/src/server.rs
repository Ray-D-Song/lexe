// SPDX-License-Identifier: Apache-2.0
use hyper::StatusCode;
use lexe_events::Emitter;
use lexe_utils::module::{export_default, ModuleInfo};
use rquickjs::{
    module::{Declarations, Exports, ModuleDef},
    Class, Ctx, Object, Result, Value,
};

pub const HTTP_METHODS: [&str; 35] = [
    "ACL",
    "BIND",
    "CHECKOUT",
    "CONNECT",
    "COPY",
    "DELETE",
    "GET",
    "HEAD",
    "LINK",
    "LOCK",
    "M-SEARCH",
    "MERGE",
    "MKACTIVITY",
    "MKCALENDAR",
    "MKCOL",
    "MOVE",
    "NOTIFY",
    "OPTIONS",
    "PATCH",
    "POST",
    "PROPFIND",
    "PROPPATCH",
    "PURGE",
    "PUT",
    "QUERY",
    "REBIND",
    "REPORT",
    "SEARCH",
    "SOURCE",
    "SUBSCRIBE",
    "TRACE",
    "UNBIND",
    "UNLINK",
    "UNLOCK",
    "UNSUBSCRIBE",
];

pub struct HttpModule;
impl ModuleDef for HttpModule {
    fn declare(declare: &Declarations) -> Result<()> {
        for name in [
            "createServer",
            "Server",
            "IncomingMessage",
            "OutgoingMessage",
            "ServerResponse",
            "ClientRequest",
            "Agent",
            "globalAgent",
            "METHODS",
            "STATUS_CODES",
            "maxHeaderSize",
            "setMaxIdleHTTPParsers",
            "validateHeaderName",
            "validateHeaderValue",
            // Node 22+ client-side WebSocket and Event classes.
            "WebSocket",
            "CloseEvent",
            "MessageEvent",
            "_connectionListener",
            // Client entrypoints
            "get",
            "request",
            "default",
        ] {
            declare.declare(name)?;
        }
        Ok(())
    }
    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        lexe_buffer::init(ctx)?;
        lexe_events::init(ctx)?;
        export_default(ctx, exports, |default| {
            // The lazy global reads this exact constructor, including its constants.
            use crate::websocket::{WebSocket, CLOSED, CLOSING, CONNECTING, OPEN};
            use rquickjs::{atom::PredefinedAtom, object::Property};
            if let Some(ctor) = Class::<WebSocket>::create_constructor(ctx)? {
                let proto = WebSocket::inherit_event_target(ctx, &ctor)?;
                lexe_utils::class::enumerable_members(&proto)?;
                for (key, value) in [
                    ("CONNECTING", CONNECTING),
                    ("OPEN", OPEN),
                    ("CLOSING", CLOSING),
                    ("CLOSED", CLOSED),
                ] {
                    proto.prop(key, Property::from(value).enumerable())?;
                    ctor.prop(key, Property::from(value).enumerable())?;
                }
                proto.prop(
                    PredefinedAtom::SymbolToStringTag,
                    Property::from("WebSocket").configurable(),
                )?;
                lexe_events::install_event_handlers(
                    ctx,
                    &proto,
                    &["open", "message", "close", "error"],
                )?;
                default.set("WebSocket", ctor)?;
            }
            default.set("METHODS", HTTP_METHODS.to_vec())?;
            default.set("maxHeaderSize", crate::default_max_header_size())?;
            let status_codes = Object::new(ctx.clone())?;
            for code in 100..=599 {
                if let Ok(status) = StatusCode::from_u16(code) {
                    if let Some(reason) = status.canonical_reason() {
                        status_codes.set(code, reason)?;
                    }
                }
            }
            default.set("STATUS_CODES", status_codes)?;
            let globals = ctx.globals();
            default.set("CloseEvent", globals.get::<_, Value>("CloseEvent")?)?;
            default.set("MessageEvent", globals.get::<_, Value>("MessageEvent")?)?;
            crate::http1::install(ctx, default)?;
            Ok(())
        })
    }
}
impl From<HttpModule> for ModuleInfo<HttpModule> {
    fn from(module: HttpModule) -> Self {
        ModuleInfo {
            name: "http",
            module,
        }
    }
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod server_tests;
