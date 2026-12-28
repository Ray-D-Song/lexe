//! Opt-in Node diagnostics. Keep these modules out of normal name resolution.
use lexe_core::modules::module_builder::ModuleBuilder;
use lexe_utils::module::{export_default, ModuleInfo};
use rquickjs::{
    module::{Declarations, Exports, ModuleDef},
    prelude::Func,
    Ctx, Result,
};

pub fn expose(builder: ModuleBuilder) -> ModuleBuilder {
    builder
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

struct InternalUtil;

const UTIL_EXPORTS: [&str; 4] = [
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
        // These operations execute as builtin bytecode. QuickJS leaves the
        // caller's legacy RegExp properties intact across builtin matches.
        let api: rquickjs::Object = ctx.eval(r#"(() => {
          const call = Function.call.bind(Function.call);
          const proto = RegExp.prototype;
          const exec = proto.exec, replace = proto[Symbol.replace], split = proto[Symbol.split];
          return {
            WeakReference: class WeakReference extends WeakRef {
              get() { return this.deref(); }
            },
            SideEffectFreeRegExpPrototypeExec(re, text) { return call(exec, re, text); },
            SideEffectFreeRegExpPrototypeSymbolReplace(re, text, sub) { return call(replace, re, text, sub); },
            SideEffectFreeRegExpPrototypeSymbolSplit(re, text, limit) { return call(split, re, text, limit); },
          };
        })()"#)?;
        export_default(ctx, exports, |default| {
            for name in UTIL_EXPORTS {
                default.set(name, api.get::<_, rquickjs::Function>(name)?)?;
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
        // Lexe propagates AsyncLocalStorage via async IDs, without V8 frames.
        export_default(ctx, exports, |default| default.set("enabled", false))
    }
}

pub fn expose_gc(ctx: &Ctx<'_>) -> Result<()> {
    ctx.globals().set(
        "gc",
        Func::from(|ctx: Ctx<'_>| {
            ctx.run_gc();
            lexe_utils::perf::flush_pending_gc(&ctx);
        }),
    )
}
