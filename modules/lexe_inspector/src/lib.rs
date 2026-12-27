// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//! In-process memory profiling plus discovery of an opt-in CLI endpoint.
//! Session remains local and supports a subset of the HeapProfiler domain.

use lexe_utils::module::{export_default, ModuleInfo};
use rquickjs::{
    module::{Declarations, Exports, ModuleDef},
    prelude::Func,
    Ctx, Function, IntoJs, Result, Value,
};

#[derive(rquickjs::JsLifetime)]
struct Endpoint(String);

pub fn set_url(ctx: &Ctx<'_>, endpoint: String) {
    let _ = ctx.store_userdata(Endpoint(endpoint));
}

fn url<'js>(ctx: Ctx<'js>) -> Result<Value<'js>> {
    ctx.userdata::<Endpoint>()
        .map(|s| s.0.clone())
        .into_js(&ctx)
}

const SESSION_JS: &str = r#"(function () {
  let Base = class {};
  try {
    const events = require("node:events");
    if (events && typeof events.EventEmitter === "function") {
      Base = events.EventEmitter;
    }
  } catch {}
  class Session extends Base {
    #connected = false;
    #sampling = false;

    connect() {
      this.#connected = true;
    }

    connectToMainThread() {
      const error = new Error("Cross-thread Inspector sessions are not available");
      error.code = "ERR_INSPECTOR_NOT_AVAILABLE";
      throw error;
    }

    disconnect() {
      if (this.#sampling) {
        try { require("lexe:diagnostics").stopHeapSampling(); } catch {}
        this.#sampling = false;
      }
      this.#connected = false;
    }

    post(method, params, callback) {
      if (typeof params === "function") { callback = params; params = undefined; }
      const run = async () => {
        if (!this.#connected) {
          const error = new Error("Session is not connected");
          error.code = "ERR_INSPECTOR_NOT_CONNECTED";
          throw error;
        }
        const supported = ["HeapProfiler.enable", "HeapProfiler.disable", "HeapProfiler.collectGarbage", "HeapProfiler.startSampling", "HeapProfiler.getSamplingProfile", "HeapProfiler.stopSampling", "HeapProfiler.takeHeapSnapshot"];
        if (!supported.includes(method)) {
          const error = new Error(`Inspector protocol is not available in Lexe (method: ${method})`);
          error.code = "ERR_INSPECTOR_NOT_AVAILABLE";
          throw error;
        }
        const diagnostics = require("lexe:diagnostics");
        switch (method) {
          case "HeapProfiler.enable": return {};
          case "HeapProfiler.disable":
            if (this.#sampling) { diagnostics.stopHeapSampling(); this.#sampling = false; }
            return {};
          case "HeapProfiler.collectGarbage": diagnostics.collectGarbage(); return {};
          case "HeapProfiler.startSampling": diagnostics.startHeapSampling(params); this.#sampling = true; return {};
          case "HeapProfiler.getSamplingProfile":
            if (!this.#sampling) throw new Error("This session has no active heap sampling");
            return { profile: diagnostics.getHeapSamplingProfile() };
          case "HeapProfiler.stopSampling": {
            if (!this.#sampling) throw new Error("This session has no active heap sampling");
            const profile = diagnostics.stopHeapSampling(); this.#sampling = false;
            return { profile };
          }
          case "HeapProfiler.takeHeapSnapshot": {
            const stream = diagnostics.getHeapSnapshot();
            stream.setEncoding("utf8");
            await new Promise((resolve, reject) => {
              stream.on("data", chunk => {
                const message = { method: "HeapProfiler.addHeapSnapshotChunk", params: { chunk: chunk.toString("utf8") } };
                this.emit("HeapProfiler.addHeapSnapshotChunk", message);
                this.emit("inspectorNotification", message);
              });
              stream.once("end", resolve);
              stream.once("error", reject);
            });
            return {};
          }
          default: {
            const error = new Error(`Inspector protocol is not available in Lexe (method: ${method})`);
            error.code = "ERR_INSPECTOR_NOT_AVAILABLE";
            throw error;
          }
        }
      };
      const result = run();
      if (typeof callback === "function") {
        result.then(value => callback(null, value), error => callback(error));
        return;
      }
      return result;
    }
  }
  return Session;
})()"#;

pub struct InspectorModule;

impl ModuleDef for InspectorModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare("url")?;
        declare.declare("Session")?;
        declare.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        let session_ctor: Function<'js> = ctx.eval(SESSION_JS)?;
        export_default(ctx, exports, |default| {
            default.set("url", Func::from(url))?;
            default.set("Session", session_ctor)?;
            Ok(())
        })?;
        Ok(())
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
  return { Session, url: inspector.url };
})()"#;

pub struct InspectorPromisesModule;

impl ModuleDef for InspectorPromisesModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare("url")?;
        declare.declare("Session")?;
        declare.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        let exports_obj: rquickjs::Object<'js> = ctx.eval(PROMISES_JS)?;
        let url_fn: Value<'js> = exports_obj.get("url")?;
        let session_ctor: Function<'js> = exports_obj.get("Session")?;
        export_default(ctx, exports, |default| {
            default.set("url", url_fn)?;
            default.set("Session", session_ctor)?;
            Ok(())
        })?;
        Ok(())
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
