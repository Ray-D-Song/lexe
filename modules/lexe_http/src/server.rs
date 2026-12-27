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
            if let Some(proto) = Class::<crate::websocket::WebSocket>::prototype(ctx)? {
                proto.set("CONNECTING", crate::websocket::CONNECTING)?;
                proto.set("OPEN", crate::websocket::OPEN)?;
                proto.set("CLOSING", crate::websocket::CLOSING)?;
                proto.set("CLOSED", crate::websocket::CLOSED)?;
            }
            if let Some(ctor) = Class::<crate::websocket::WebSocket>::create_constructor(ctx)? {
                crate::websocket::WebSocket::add_event_emitter_prototype(ctx)?;
                ctor.set("CONNECTING", crate::websocket::CONNECTING)?;
                ctor.set("OPEN", crate::websocket::OPEN)?;
                ctor.set("CLOSING", crate::websocket::CLOSING)?;
                ctor.set("CLOSED", crate::websocket::CLOSED)?;
                // Node's WebSocket is an EventTarget: handlers are set as
                // `onopen`/`onmessage`/... properties, not through `on()`.
                // Route those onto the emitter the class already has.
                let install: rquickjs::Function = ctx.eval(
                    r#"(function (WebSocketClass) {
  for (const name of ["open", "message", "close", "error"]) {
    const slot = "_on" + name;
    Object.defineProperty(WebSocketClass.prototype, "on" + name, {
      configurable: true,
      enumerable: true,
      get() { return this[slot] || null; },
      set(handler) {
        const previous = this[slot];
        if (typeof previous === "function") this.removeListener(name, previous);
        this[slot] = typeof handler === "function" ? handler : null;
        if (typeof handler === "function") this.on(name, handler);
      },
    });
  }
  return WebSocketClass;
})"#,
                )?;
                let ctor: Value = install.call((ctor,))?;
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
