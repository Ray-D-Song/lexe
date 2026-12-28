// SPDX-License-Identifier: Apache-2.0
mod parser;
use lexe_utils::{
    perf::{self, PerfEntryKind},
    time,
};
use rquickjs::{function::Constructor, Class, Ctx, Function, JsLifetime, Object, Result, Value};

#[derive(JsLifetime)]
struct InstallHttps<'js>(Function<'js>);

const HTTP_TRACE: &str = "node,node.http";

fn trace_request(server: bool, id: Option<u64>) -> Option<u64> {
    use lexe_utils::trace_events::{self as events, json};
    if !events::enabled(HTTP_TRACE) {
        return None;
    }
    let name = if server {
        "http.server.request"
    } else {
        "http.client.request"
    };
    let phase = if id.is_some() { 'e' } else { 'b' };
    let id = id.unwrap_or_else(events::next_id);
    events::emit(HTTP_TRACE, name, phase, Some(id), || json!({}));
    Some(id)
}

fn perf_start(ctx: Ctx<'_>) -> Option<f64> {
    perf::has_observers(perf::rt_key_for_ctx(&ctx), PerfEntryKind::Http)
        .then(time::monotonic_elapsed_ms)
}
fn perf_report<'js>(ctx: Ctx<'js>, server: bool, start: f64, detail: Value<'js>) {
    let dur = (time::monotonic_elapsed_ms() - start).max(0.);
    let name = if server { "HttpRequest" } else { "HttpClient" };
    perf::emit_node_entry(&ctx, PerfEntryKind::Http, name, start, dur, |_| Ok(detail))
}

pub(crate) fn install<'js>(ctx: &Ctx<'js>, module: &Object<'js>) -> Result<()> {
    let factory: Function =
        ctx.eval(concat!(
        "(function (http, validators, allocateParser, perfStart, perfReport, traceRequest) {\n\"use strict\";\n",
        include_str!("common.js"),include_str!("outgoing.js"),include_str!("server.js"),
        include_str!("agent.js"),include_str!("client.js"),include_str!("api.js"),"\n})"
    ))?;
    let install: Function = factory.call((
        module.clone(),
        lexe_utils::error::validators(ctx)?,
        Function::new(ctx.clone(), parser::allocate)?,
        Function::new(ctx.clone(), perf_start)?,
        Function::new(ctx.clone(), perf_report)?,
        Function::new(ctx.clone(), trace_request)?,
    ))?;
    ctx.store_userdata(InstallHttps(install))?;
    Ok(())
}

#[cfg(any(
    feature = "tls-ring",
    feature = "tls-aws-lc",
    feature = "tls-graviola",
    feature = "tls-openssl"
))]
pub(crate) fn install_https<'js>(
    ctx: &Ctx<'js>,
    module: &Object<'js>,
    agent: Constructor<'js>,
    global: Class<'js, crate::Agent>,
) -> Result<()> {
    if ctx.userdata::<InstallHttps>().is_none() {
        let require: Function = ctx.globals().get("require")?;
        require.call::<_, ()>(("node:http",))?;
    }
    let factory = ctx.userdata::<InstallHttps>().unwrap().0.clone();
    factory.call((module.clone(), agent, global))
}
