// SPDX-License-Identifier: Apache-2.0
use std::fs::File;

use lexe_utils::{
    module::{export_default, ModuleInfo},
    perf,
    trace_events::{self as trace, json, Json},
};
use rquickjs::{
    module::{Declarations, Exports, ModuleDef},
    prelude::{Func, Opt},
    Ctx, Exception, Function, Object, Result, Value,
};

pub struct TraceEventsModule;

impl From<TraceEventsModule> for ModuleInfo<TraceEventsModule> {
    fn from(module: TraceEventsModule) -> Self {
        Self {
            name: "trace_events",
            module,
        }
    }
}

fn unavailable(ctx: &Ctx<'_>, reason: &str) -> rquickjs::Error {
    let Ok(err) = Exception::from_message(ctx.clone(), reason) else {
        return rquickjs::Error::Exception;
    };
    if let Err(error) = lexe_utils::error::set_code(err.as_object(), "ERR_TRACE_EVENTS_UNAVAILABLE")
    {
        return error;
    }
    err.throw()
}

fn open(ctx: &Ctx<'_>) -> Result<()> {
    if trace::started() {
        return Ok(());
    }
    let pattern = super::exec_option("--trace-event-file-pattern")
        .unwrap_or_else(|| "node_trace.${rotation}.log".into());
    let path = pattern
        .replace("${pid}", &std::process::id().to_string())
        .replace("${rotation}", "1");
    lexe_utils::permissions::ensure_fs_write(ctx, &path)?;
    let mut versions = json!({});
    super::visit_versions(|key, value| {
        versions[key] = json!(value);
        Ok(())
    })?;
    let data = json!({"versions":versions, "arch":super::ARCH, "platform":super::PLATFORM,
        "release":{"name":"lexe"}, "title":super::stats::get_title()});
    let result = File::create(path).and_then(|file| trace::start(file, data));
    result.map_err(|e| unavailable(ctx, &e.to_string()))
}

pub fn initialize(ctx: &Ctx<'_>) -> Result<()> {
    let categories = super::exec_option("--trace-event-categories").or_else(|| {
        super::has_exec_flag("--trace-events-enabled")
            .then(|| "node,node.async_hooks,v8".to_string())
    });
    let Some(list) = categories else {
        return Ok(());
    };
    let categories: Vec<_> = list
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    if categories.is_empty() {
        return Ok(());
    }
    open(ctx)?;
    trace::set_categories(&categories, true);
    if trace::enabled("node,node.bootstrap") {
        let snap = perf::node_timing_snapshot(perf::rt_key_for_ctx(ctx));
        for (name, at) in [
            ("nodeStart", snap.node_start),
            ("v8Start", snap.v8_start),
            ("environment", snap.environment),
            ("bootstrapComplete", snap.bootstrap_complete),
        ] {
            if at >= 0.0 {
                trace::milestone(name, at);
            }
        }
    }
    Ok(())
}

fn set_categories(ctx: Ctx<'_>, categories: Vec<String>, enable: bool) -> Result<()> {
    if enable {
        open(&ctx)?;
    }
    trace::set_categories(&categories, enable);
    Ok(())
}

impl ModuleDef for TraceEventsModule {
    fn declare(declare: &Declarations<'_>) -> Result<()> {
        for name in ["createTracing", "getEnabledCategories", "default"] {
            declare.declare(name)?;
        }
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        if super::stats::worker_thread_id().is_some() {
            return Err(unavailable(
                ctx,
                "Trace events are unavailable in worker threads",
            ));
        }
        let factory: Function = ctx.eval(include_str!("trace_events.js"))?;
        export_default(ctx, exports, |api| {
            factory.call((
                api.clone(),
                lexe_utils::error::validators(ctx)?,
                Func::from(set_categories),
                Func::from(trace::categories),
            ))
        })
    }
}

fn internal_trace<'js>(
    ctx: Ctx<'js>,
    phase: u32,
    group: String,
    name: String,
    id: Opt<u64>,
    data: Opt<Value<'js>>,
) -> Result<()> {
    if !trace::enabled(&group) {
        return Ok(());
    }
    let Some(phase) = char::from_u32(phase) else {
        return Ok(());
    };
    let mut args = json!({});
    if let Some(data) = data.0 {
        if let Some(text) = ctx.json_stringify(data)? {
            if let Ok(value) = serde_json::from_str::<Json>(&text.to_string()?) {
                args["data"] = value;
            }
        }
    }
    trace::emit(&group, &name, phase, id.0, || args);
    Ok(())
}

/// Exposed by internal/test/binding only when --expose-internals is active.
pub fn binding<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    let api = Object::new(ctx.clone())?;
    api.set("trace", Func::from(internal_trace))?;
    api.set(
        "isTraceCategoryEnabled",
        Func::from(|name: String| trace::enabled(&name)),
    )?;
    Ok(api)
}
