// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//! Process-local sessions plus the optional loopback transport installed by
//! the CLI. Embedders can use the profiling API without a TCP listener.

use lexe_utils::module::{export_object, ModuleInfo};
use rquickjs::{
    module::{Declarations, Exports, ModuleDef},
    prelude::Func,
    Ctx, Exception, Function, Object, Result,
};

/// Runtime-provided transport. No JS references or strong VM handles may
/// be kept here, including while waiting for a client to attach.
pub trait Transport {
    fn url(&self) -> Option<String>;
    fn open(&self, ctx: &Ctx<'_>, port: u16) -> std::result::Result<(), String>;
    fn close(&self);
    fn wait_for_debugger(&self, ctx: &Ctx<'_>) -> bool;
    fn publish(&self, runtime: bool, event: String);
}

struct Endpoint(Box<dyn Transport>);

// Implementations are 'static and do not contain lifetime-bound JS values.
unsafe impl<'js> rquickjs::JsLifetime<'js> for Endpoint {
    type Changed<'to> = Self;
}

pub fn install(ctx: &Ctx<'_>, transport: impl Transport + 'static) -> Result<()> {
    ctx.store_userdata(Endpoint(Box::new(transport)))
        .map_err(|_| Exception::throw_message(ctx, "Cannot install inspector transport"))?;
    Ok(())
}

pub fn url(ctx: Ctx<'_>) -> Option<String> {
    ctx.userdata::<Endpoint>()
        .and_then(|endpoint| endpoint.0.url())
}

fn open(ctx: Ctx<'_>, port: u16) -> Result<()> {
    let Some(endpoint) = ctx.userdata::<Endpoint>() else {
        return Err(lexe_utils::error::with_code(
            &ctx,
            Exception::throw_message(&ctx, "No inspector transport available"),
            "ERR_INSPECTOR_NOT_AVAILABLE",
        ));
    };
    endpoint
        .0
        .open(&ctx, port)
        .map_err(|message| Exception::throw_message(&ctx, &message))
}

fn close(ctx: Ctx<'_>) {
    if let Some(endpoint) = ctx.userdata::<Endpoint>() {
        endpoint.0.close();
    }
}

fn wait_for_debugger(ctx: Ctx<'_>) -> bool {
    ctx.userdata::<Endpoint>()
        .is_some_and(|endpoint| endpoint.0.wait_for_debugger(&ctx))
}

fn publish(ctx: Ctx<'_>, runtime: bool, event: String) {
    if let Some(endpoint) = ctx.userdata::<Endpoint>() {
        endpoint.0.publish(runtime, event);
    }
}

fn declare_inspector(declare: &Declarations) -> Result<()> {
    for key in [
        "open",
        "close",
        "url",
        "waitForDebugger",
        "console",
        "Session",
        "Network",
        "default",
    ] {
        declare.declare(key)?;
    }
    Ok(())
}

pub struct InspectorModule;

impl ModuleDef for InspectorModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare_inspector(declare)
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        let factory: Function = ctx.eval(include_str!("session.js"))?;
        let module: Object = factory.call((
            Func::from(open),
            Func::from(close),
            Func::from(url),
            Func::from(wait_for_debugger),
            Func::from(publish),
            lexe_utils::ctx::host_data(ctx)?,
        ))?;
        export_object(exports, module)
    }
}

impl From<InspectorModule> for ModuleInfo<InspectorModule> {
    fn from(val: InspectorModule) -> Self {
        ModuleInfo {
            name: "inspector",
            module: val,
        }
    }
}

const PROMISES_JS: &str = r#"(function () {
  const inspector = require("node:inspector");
  class Session extends inspector.Session {
    async post(method, params) {
      if (params !== undefined && (typeof params !== "object" || params === null)) {
        const err = new TypeError(
          `The "params" argument must be of type object. Received ${params === null ? "null" : typeof params}`
        );
        err.code = "ERR_INVALID_ARG_TYPE";
        throw err;
      }
      return super.post(method, params);
    }
  }
  Object.defineProperty(Session.prototype, "post", { enumerable: true });
  return { ...inspector, Session };
})()"#;

pub struct InspectorPromisesModule;

impl ModuleDef for InspectorPromisesModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare_inspector(declare)
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        let module: Object = ctx.eval(PROMISES_JS)?;
        export_object(exports, module)
    }
}

impl From<InspectorPromisesModule> for ModuleInfo<InspectorPromisesModule> {
    fn from(val: InspectorPromisesModule) -> Self {
        ModuleInfo {
            name: "inspector/promises",
            module: val,
        }
    }
}

#[cfg(test)]
mod tests {
    use lexe_test::{call_test, test_async_with, ModuleEvaluator};

    use super::*;

    #[tokio::test]
    async fn test_inspector_url_and_session() {
        test_async_with(|ctx| {
            Box::pin(async move {
                ModuleEvaluator::eval_rust::<InspectorModule>(ctx.clone(), "inspector")
                    .await
                    .unwrap();

                let module = ModuleEvaluator::eval_js(
                    ctx.clone(),
                    "test_inspector",
                    r#"
                        import inspector, { url, Session } from 'inspector';
                        export async function test() {
                          if (typeof url !== 'function') throw new Error('url missing');
                          if (url() !== undefined) throw new Error('url should be undefined');
                          if (inspector.url !== url) throw new Error('default/named url mismatch');
                          if (typeof Session !== 'function' || inspector.Session !== Session) {
                            throw new Error('Session export missing');
                          }
                          const s = new Session();
                          s.connect();
                          let cbErr;
                          await new Promise((resolve) => {
                            s.post('Profiler.enable', (err) => {
                              cbErr = err;
                              resolve();
                            });
                          });
                          if (!cbErr || cbErr.code !== 'ERR_INSPECTOR_NOT_AVAILABLE') {
                            throw new Error('unexpected post callback error');
                          }
                          s.disconnect();
                          return true;
                        }
                    "#,
                )
                .await
                .unwrap();
                let result = call_test::<bool, _>(&ctx, &module, ()).await;
                assert!(result);
            })
        })
        .await;
    }
}
