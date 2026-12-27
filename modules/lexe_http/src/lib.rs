// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use lexe_utils::module::{export_default, ModuleInfo};
use rquickjs::{
    module::{Declarations, Exports, ModuleDef},
    Class, Ctx, Result,
};

pub use self::config::*;
mod websocket;
pub use self::server::HttpModule;

#[cfg(any(
    feature = "tls-ring",
    feature = "tls-aws-lc",
    feature = "tls-graviola",
    feature = "tls-openssl"
))]
mod client;
mod config;
mod http1;
mod server;

#[cfg(any(
    feature = "tls-ring",
    feature = "tls-aws-lc",
    feature = "tls-graviola",
    feature = "tls-openssl"
))]
mod agent;

#[cfg(any(
    feature = "tls-ring",
    feature = "tls-aws-lc",
    feature = "tls-graviola",
    feature = "tls-openssl"
))]
pub use self::{agent::Agent, client::*};

/// Resolve on first use so a CLI that never uses WebSocket does not have to
/// initialize the HTTP and stream modules during startup.
pub fn init(ctx: &Ctx<'_>) -> Result<()> {
    ctx.eval(r#"
        (() => {
          function set(value) {
            Object.defineProperty(globalThis, "WebSocket", { value, configurable: true, writable: true });
          }
          Object.defineProperty(globalThis, "WebSocket", {
            configurable: true,
            get() {
              const ctor = require("node:http").WebSocket;
              set(ctor);
              return ctor;
            },
            set,
          });
        })()
    "#)
}

pub struct HttpsModule;

impl ModuleDef for HttpsModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare("Agent")?;
        declare.declare("Server")?;
        declare.declare("createServer")?;
        declare.declare("get")?;
        declare.declare("request")?;
        declare.declare("globalAgent")?;
        declare.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        export_default(ctx, exports, |default| {
            #[cfg(any(
                feature = "tls-ring",
                feature = "tls-aws-lc",
                feature = "tls-graviola",
                feature = "tls-openssl"
            ))]
            {
                let native = Class::<Agent>::create_constructor(ctx)?.unwrap();
                let global = Agent::new_global(ctx)?;
                crate::http1::install_https(ctx, default, native, global)?;
            }
            #[cfg(not(any(
                feature = "tls-ring",
                feature = "tls-aws-lc",
                feature = "tls-graviola",
                feature = "tls-openssl"
            )))]
            {
                let stub: rquickjs::Function = ctx.eval(
                    r#"(function(){
  return function httpsStub() {
    throw new Error("https module requires a TLS feature build");
  };
})"#,
                )?;
                default.set("Agent", rquickjs::Value::new_undefined(ctx.clone()))?;
                default.set("Server", rquickjs::Value::new_undefined(ctx.clone()))?;
                default.set("globalAgent", rquickjs::Value::new_undefined(ctx.clone()))?;
                default.set("createServer", stub.clone())?;
                default.set("get", stub.clone())?;
                default.set("request", stub)?;
            }

            Ok(())
        })
    }
}

impl From<HttpsModule> for ModuleInfo<HttpsModule> {
    fn from(val: HttpsModule) -> Self {
        ModuleInfo {
            name: "https",
            module: val,
        }
    }
}
