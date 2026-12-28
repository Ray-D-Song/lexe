//! Opt-in Node diagnostics. Keep these modules out of normal name resolution.
use lexe_core::modules::module_builder::ModuleBuilder;
use lexe_utils::module::{export_default, ModuleInfo};
use rquickjs::{
    module::{Declarations, Exports, ModuleDef},
    Ctx, Function, Result,
};

pub fn expose(builder: ModuleBuilder) -> ModuleBuilder {
    #[cfg(feature = "base")]
    let builder = builder
        .with_module(ModuleInfo {
            name: "internal/encoding",
            module: InternalEncoding,
        })
        .with_module(ModuleInfo {
            name: "internal/event_target",
            module: EventTargetInternals,
        })
        .with_module(ModuleInfo {
            name: "internal/fs/utils",
            module: lexe_core::modules::fs::FsUtilsModule,
        });
    builder
        .with_module(ModuleInfo {
            name: "internal/errors",
            module: InternalErrors,
        })
        .with_module(ModuleInfo {
            name: "internal/options",
            module: InternalOptions,
        })
        .with_module(ModuleInfo {
            name: "internal/async_context_frame",
            module: AsyncContextFrame,
        })
        .with_module(ModuleInfo {
            name: "internal/util",
            module: InternalUtil,
        })
        .with_module(ModuleInfo {
            name: "internal/test/binding",
            module: TestBinding,
        })
}

struct InternalErrors;

impl ModuleDef for InternalErrors {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare("aggregateTwoErrors")?;
        declare.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        let combine: Function = ctx.eval(
            r#"(function aggregateTwoErrors(inner, outer) {
            if (!inner || !outer || inner === outer) return outer || inner;
            if (Array.isArray(outer.errors)) {
                outer.errors.push(inner);
                return outer;
            }
            const combined = new AggregateError([outer, inner], outer.message);
            combined.code = outer.code;
            Error.captureStackTrace(combined, aggregateTwoErrors);
            return combined;
        })"#,
        )?;
        export_default(ctx, exports, |object| {
            object.set("aggregateTwoErrors", combine)
        })
    }
}

#[cfg(feature = "base")]
struct InternalEncoding;

#[cfg(feature = "base")]
impl ModuleDef for InternalEncoding {
    fn declare(declare: &Declarations) -> Result<()> {
        for name in [
            "TextDecoder",
            "TextEncoder",
            "getEncodingFromLabel",
            "default",
        ] {
            declare.declare(name)?;
        }
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        use lexe_core::modules::util::text_decoder::get_encoding_from_label;
        export_default(ctx, exports, |default| {
            for name in ["TextDecoder", "TextEncoder"] {
                default.set(name, ctx.globals().get::<_, Function>(name)?)?;
            }
            default.set(
                "getEncodingFromLabel",
                rquickjs::function::Func::from(get_encoding_from_label),
            )
        })
    }
}

#[cfg(feature = "base")]
struct EventTargetInternals;

#[cfg(feature = "base")]
impl ModuleDef for EventTargetInternals {
    fn declare(declare: &Declarations) -> Result<()> {
        for name in [
            "Event",
            "CustomEvent",
            "EventTarget",
            "NodeEventTarget",
            "kWeakHandler",
            "kEvents",
            "defineEventHandler",
            "default",
        ] {
            declare.declare(name)?;
        }
        Ok(())
    }
    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        lexe_utils::module::export_object(
            exports,
            lexe_core::modules::events::event_target_internals(ctx)?,
        )
    }
}

struct TestBinding;

impl ModuleDef for TestBinding {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare("internalBinding")?.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        if lexe_utils::permissions::is_enabled() {
            return Err(lexe_utils::permissions::deny_error(
                ctx,
                "internalBinding",
                None,
            ));
        }
        let seed = unsafe {
            rquickjs::qjs::JS_GetAtomHashSeed(rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()))
        };
        let make:rquickjs::Function=ctx.eval(r#"((seed, traceEvents)=>{
          const v8={getHashSeed:()=>BigInt(seed)};
          const methods={
            resetStdioForTesting() {
              const { Readable, Writable }=require('node:stream');
              const { fstatSync }=require('node:fs');
              for(const [fd,name] of ['stdin','stdout','stderr'].entries()){
                const stream=process[name];
                const set=value=>Object.defineProperty(process,name,{configurable:true,enumerable:true,writable:true,value});
                Object.defineProperty(process,name,{configurable:true,enumerable:true,set,get(){
                  let value=stream;
                  try { fstatSync(fd); } catch(err) {
                    if(err.code!=='EBADF')throw err;
                    value=fd===0 ? new Readable({read(){this.push(null);}})
                      : new Writable({write(chunk,encoding,cb){cb();}});
                    value.fd=fd;
                  }
                  set(value);
                  return value;
                }});
              }
            }
          };
          return function internalBinding(name) {
            if(name==="process_methods")return methods;
            if(name==="v8")return v8;
            if(name==="trace_events")return traceEvents;
            return process.binding(name);
          };
        })"#)?;
        let binding: rquickjs::Function =
            make.call((seed, lexe_process::trace_events::binding(ctx)?))?;
        export_default(ctx, exports, |default| {
            default.set("internalBinding", binding)
        })
    }
}

struct InternalOptions;

// Read the same parsed CLI and NODE_OPTIONS values as the isolate startup
// path. Unknown options stay undefined, including engine-specific flags.
fn get_option_value<'js>(ctx: Ctx<'js>, key: String) -> Result<rquickjs::Value<'js>> {
    use lexe_process::{exec_option, has_exec_flag, visit_exec_options};
    use rquickjs::IntoJs;
    let (name, negate) = match key.strip_prefix("--no-") {
        Some(suffix) => (format!("--{suffix}"), true),
        None => (key, false),
    };
    let value = match name.as_str() {
        "--expose-internals"
        | "--trace-warnings"
        | "--throw-deprecation"
        | "--trace-deprecation"
        | "--experimental-vm-modules"
        | "--experimental-eventsource"
        | "--preserve-symlinks"
        | "--preserve-symlinks-main"
        | "--frozen-intrinsics"
        | "--experimental-transform-types"
        | "--trace-exit" => has_exec_flag(&name),
        "--async-context-frame"
        | "--experimental-sqlite"
        | "--experimental-websocket"
        | "--experimental-require-module"
        | "--experimental-strip-types"
        | "--addons"
        | "--deprecation" => !has_exec_flag(&format!("--no-{}", &name[2..])),
        "--warnings" => !has_exec_flag("--no-warnings"),
        "--pending-deprecation" => lexe_process::pending_deprecation(&ctx),
        "--enable-source-maps" => lexe_process::source_maps_default(),
        "--permission" => lexe_utils::permissions::is_enabled(),
        "--test-isolation" if !negate => {
            let mut isolation = "process".to_owned();
            visit_exec_options(|flag, value| {
                if matches!(flag, "--test-isolation" | "--experimental-test-isolation") {
                    if let Some(value) = value {
                        isolation = value.to_owned();
                    }
                }
            });
            return isolation.into_js(&ctx);
        },
        "--dns-result-order" | "--disable-proto" | "--redirect-warnings" if !negate => {
            return exec_option(&name).unwrap_or_default().into_js(&ctx);
        },
        "--import" | "--require" if !negate => {
            let mut values = Vec::new();
            visit_exec_options(|flag, value| {
                if flag == name || (flag == "-r" && name == "--require") {
                    if let Some(value) = value {
                        values.push(value.to_owned());
                    }
                }
            });
            return values.into_js(&ctx);
        },
        _ => return Ok(rquickjs::Value::new_undefined(ctx)),
    };
    (value != negate).into_js(&ctx)
}

impl ModuleDef for InternalOptions {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare("getOptionValue")?.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        export_default(ctx, exports, |default| {
            default.set(
                "getOptionValue",
                rquickjs::function::Func::from(get_option_value),
            )
        })
    }
}

struct InternalUtil;

const UTIL_EXPORTS: [&str; 6] = [
    "customInspectSymbol",
    "customPromisifyArgs",
    "WeakReference",
    "SideEffectFreeRegExpPrototypeExec",
    "SideEffectFreeRegExpPrototypeSymbolReplace",
    "SideEffectFreeRegExpPrototypeSymbolSplit",
];

impl ModuleDef for InternalUtil {
    fn declare(declare: &Declarations) -> Result<()> {
        for name in UTIL_EXPORTS {
            declare.declare(name)?;
        }
        declare.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        use lexe_utils::primordials::{BasePrimordials, Primordial};
        // These operations execute as builtin bytecode. QuickJS leaves the
        // caller's legacy RegExp properties intact across builtin matches.
        let api: rquickjs::Object = ctx.eval(r#"(() => {
          const call = Function.call.bind(Function.call);
          const proto = RegExp.prototype;
          const exec = proto.exec, replace = proto[Symbol.replace], split = proto[Symbol.split];
          return {
            customInspectSymbol: require("node:util").inspect.custom,
            WeakReference: class WeakReference extends WeakRef {
              get() { return this.deref(); }
            },
            SideEffectFreeRegExpPrototypeExec(re, text) { return call(exec, re, text); },
            SideEffectFreeRegExpPrototypeSymbolReplace(re, text, sub) { return call(replace, re, text, sub); },
            SideEffectFreeRegExpPrototypeSymbolSplit(re, text, limit) { return call(split, re, text, limit); },
          };
        })()"#)?;
        api.set(
            "customPromisifyArgs",
            BasePrimordials::get(ctx)?.custom_promisify_args.clone(),
        )?;
        export_default(ctx, exports, |default| {
            for name in UTIL_EXPORTS {
                default.set(name, api.get::<_, rquickjs::Value>(name)?)?;
            }
            Ok(())
        })
    }
}

struct AsyncContextFrame;

impl ModuleDef for AsyncContextFrame {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare("enabled")?.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        #[cfg(feature = "base")]
        {
            let frame = lexe_core::modules::async_hooks::context_frame(ctx)?;
            exports.export("enabled", frame.get::<_, bool>("enabled")?)?;
            exports.export("default", frame)?;
            Ok(())
        }
        #[cfg(not(feature = "base"))]
        export_default(ctx, exports, |default| default.set("enabled", false))
    }
}

pub fn expose_gc(ctx: &Ctx<'_>) -> Result<()> {
    let collect: Function = ctx.globals().get("__gc")?;
    // Async GC must cross a job boundary so WeakRef targets kept alive by
    // the current job are eligible for collection when the GC actually runs.
    let factory: Function = ctx.eval(
        r#"(collect => {
        const schedule = setImmediate;
        const PromiseCtor = Promise;
        return function gc(...args) {
            if (args[0]?.execution !== "async") return collect();
            return new PromiseCtor((resolve, reject) => schedule(() => {
                try { resolve(collect()); } catch (error) { reject(error); }
            }));
        };
    })"#,
    )?;
    ctx.globals()
        .set("gc", factory.call::<_, Function>((collect,))?)
}
