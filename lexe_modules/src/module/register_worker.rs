// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Worker-thread async customization hooks backing `module.register()`.
//!
//! Spawns a dedicated OS worker VM via a runner registered at binary startup
//! (mirroring `lexe_worker_threads::set_worker_isolate_runner`) so `lexe_modules`
//! has no circular dependency on `lexe_core` / `Vm`, while supporting full
//! `initialize(data)`, `transferList` (`MessagePort` via `clone_wire`), async
//! `resolve`/`load`, and a single asynchronous chain in the worker realm.

use std::{
    cell::RefCell,
    rc::Rc,
    sync::{mpsc as std_mpsc, OnceLock},
    thread::JoinHandle,
};

use lexe_utils::clone_wire::{deserialize, serialize, CloneWirePayload};
use rquickjs::{
    function::{Constructor, Opt, Rest},
    Ctx, Exception, Function, Object, Result, Value,
};
use tokio::sync::mpsc as tokio_mpsc;
use url::Url;

use super::{Hook, ModuleHookState};

#[derive(rquickjs::JsLifetime)]
pub struct InternalLoader;

/// An import initiated by a loader sees the previously registered loaders,
/// not the loader that issued it. Dispatch within the same isolate to retain
/// hook state and avoid a synchronous round trip to the waiting main thread.
pub(super) fn resolve_nested(ctx: &Ctx<'_>, base: &str, name: &str) -> Result<Option<String>> {
    let Ok(dispatch) = ctx.globals().get::<_, Function>("__lexeDispatchLoader") else {
        return Ok(None);
    };
    let nested: Function = dispatch.get("resolveNested")?;
    let parent = super::resolver::path_or_url_to_file_url(base);
    let context = super::hooks::context(ctx, false)?;
    context.set("parentURL", parent)?;
    let response: Value = nested.call((name, context))?;
    let Some(promise) = response.as_promise() else {
        return Ok(None);
    };
    let result: Object = promise.finish()?;
    result.get("url")
}

pub enum HookResponse {
    Complete {
        success: bool,
        value: CloneWirePayload,
        code: Option<String>,
    },
    Unsettled,
    Error(String),
}

pub enum HooksRequest {
    Invoke {
        kind: &'static str,
        input: String,
        data: CloneWirePayload,
        reply: std_mpsc::SyncSender<HookResponse>,
    },
    Shutdown,
}

pub struct ModuleHooksWorkerStart {
    pub from_main: tokio_mpsc::UnboundedReceiver<HooksRequest>,
    pub ready_tx: std_mpsc::SyncSender<std::result::Result<(), String>>,
}

pub type ModuleHooksWorkerRunner = fn(ModuleHooksWorkerStart);

static HOOKS_WORKER_RUNNER: OnceLock<ModuleHooksWorkerRunner> = OnceLock::new();

pub fn set_module_hooks_worker_runner(runner: ModuleHooksWorkerRunner) {
    let _ = HOOKS_WORKER_RUNNER.set(runner);
}

#[derive(Clone)]
pub struct HooksWorkerClient {
    tx: tokio_mpsc::UnboundedSender<HooksRequest>,
    join: Rc<RefCell<Option<JoinHandle<()>>>>,
}

impl Drop for HooksWorkerClient {
    fn drop(&mut self) {
        if Rc::strong_count(&self.join) == 1 {
            self.shutdown();
        }
    }
}

impl HooksWorkerClient {
    pub fn start() -> std::result::Result<Self, String> {
        let runner = HOOKS_WORKER_RUNNER.get().copied().ok_or_else(|| {
            "Module customization hooks worker runner is not initialized".to_string()
        })?;
        let (tx, rx) = tokio_mpsc::unbounded_channel();
        let (ready_tx, ready_rx) = std_mpsc::sync_channel(1);
        let handle = std::thread::Builder::new()
            .name("lexe-module-hooks".to_string())
            // The JS stack limit excludes native frames and error handling.
            .stack_size(6 * 1024 * 1024)
            .spawn(move || {
                runner(ModuleHooksWorkerStart {
                    from_main: rx,
                    ready_tx,
                });
            })
            .map_err(|e| format!("Failed to spawn module hooks worker: {e}"))?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                tx,
                join: Rc::new(RefCell::new(Some(handle))),
            }),
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            },
            Err(_) => {
                let _ = handle.join();
                Err("Module hooks worker exited before initialization".to_string())
            },
        }
    }

    pub fn shutdown(&self) {
        let _ = self.tx.send(HooksRequest::Shutdown);
        if let Some(handle) = self.join.borrow_mut().take() {
            let _ = handle.join();
        }
    }
}

fn ensure_worker_client(ctx: &Ctx<'_>) -> Result<HooksWorkerClient> {
    let binding = ctx
        .userdata::<RefCell<ModuleHookState>>()
        .ok_or_else(|| Exception::throw_reference(ctx, "ModuleHookState missing"))?;
    if let Some(client) = binding.borrow().worker.clone() {
        return Ok(client);
    }
    if !lexe_utils::permissions::has("worker", None) {
        return Err(lexe_utils::permissions::deny_error(ctx, "worker", None));
    }
    let client = HooksWorkerClient::start().map_err(|e| Exception::throw_message(ctx, &e))?;
    binding.borrow_mut().worker = Some(client.clone());
    Ok(client)
}

fn throw_code(ctx: &Ctx<'_>, ctor_name: &str, code: &str, message: &str) -> rquickjs::Error {
    if let Ok(ctor) = ctx.globals().get::<_, Constructor>(ctor_name) {
        if let Ok(err) = ctor.construct::<_, Object>((message,)) {
            let _ = err.set("code", code);
            return ctx.throw(err.into_value());
        }
    }
    Exception::throw_type(ctx, message)
}

fn js_value_to_url_string(ctx: &Ctx<'_>, val: &Value<'_>, role: &str) -> Result<String> {
    if let Some(s) = val.as_string() {
        return s.to_string();
    }
    if let Some(obj) = val.as_object() {
        if let Ok(href) = obj.get::<_, String>("href") {
            return Ok(href);
        }
    }
    Err(throw_code(
        ctx,
        "TypeError",
        "ERR_INVALID_ARG_TYPE",
        &format!("The \"{role}\" argument must be a string or URL instance"),
    ))
}

fn resolve_specifier_against_parent(
    ctx: &Ctx<'_>,
    specifier: &str,
    parent_url: &str,
) -> Result<String> {
    if let Ok(u) = Url::parse(specifier) {
        return Ok(u.to_string());
    }
    if specifier.starts_with('/') {
        let base = Url::parse(parent_url).map_err(|_| {
            throw_code(
                ctx,
                "TypeError",
                "ERR_UNSUPPORTED_RESOLVE_REQUEST",
                &format!(
                    "Failed to resolve module specifier \"{specifier}\" from \"{parent_url}\": Invalid relative URL or base scheme is not hierarchical."
                ),
            )
        })?;
        return base.join(specifier).map(|u| u.to_string()).map_err(|_| {
            throw_code(
                ctx,
                "TypeError",
                "ERR_UNSUPPORTED_RESOLVE_REQUEST",
                &format!(
                    "Failed to resolve module specifier \"{specifier}\" from \"{parent_url}\": Invalid relative URL or base scheme is not hierarchical."
                ),
            )
        });
    }
    if specifier.starts_with("./") || specifier.starts_with("../") {
        let base = Url::parse(parent_url).map_err(|_| {
            throw_code(
                ctx,
                "TypeError",
                "ERR_UNSUPPORTED_RESOLVE_REQUEST",
                &format!(
                    "Failed to resolve module specifier \"{specifier}\" from \"{parent_url}\": Invalid relative URL or base scheme is not hierarchical."
                ),
            )
        })?;
        if base.cannot_be_a_base() {
            return Err(throw_code(
                ctx,
                "TypeError",
                "ERR_UNSUPPORTED_RESOLVE_REQUEST",
                &format!(
                    "Failed to resolve module specifier \"{specifier}\" from \"{parent_url}\": Invalid relative URL or base scheme is not hierarchical."
                ),
            ));
        }
        return base.join(specifier).map(|u| u.to_string()).map_err(|_| {
            throw_code(
                ctx,
                "TypeError",
                "ERR_UNSUPPORTED_RESOLVE_REQUEST",
                &format!(
                    "Failed to resolve module specifier \"{specifier}\" from \"{parent_url}\": Invalid relative URL or base scheme is not hierarchical."
                ),
            )
        });
    }

    // Bare specifier: try PackageResolver against parent path; if parent isn't hierarchical, throw ERR_UNSUPPORTED_RESOLVE_REQUEST
    let base = Url::parse(parent_url).map_err(|_| {
        throw_code(
            ctx,
            "TypeError",
            "ERR_UNSUPPORTED_RESOLVE_REQUEST",
            &format!(
                "Failed to resolve module specifier \"{specifier}\" from \"{parent_url}\": Invalid relative URL or base scheme is not hierarchical."
            ),
        )
    })?;
    if base.cannot_be_a_base() || base.scheme() != "file" {
        return Err(throw_code(
            ctx,
            "TypeError",
            "ERR_UNSUPPORTED_RESOLVE_REQUEST",
            &format!(
                "Failed to resolve module specifier \"{specifier}\" from \"{parent_url}\": Invalid relative URL or base scheme is not hierarchical."
            ),
        ));
    }
    let parent_path = super::resolver::file_url_to_path_and_query(parent_url)
        .map(|(p, _)| p)
        .unwrap_or_else(|| parent_url.to_string());
    let resolved = super::resolver::default_esm_resolve(ctx, specifier, &parent_path)?;
    Ok(super::resolver::path_or_url_to_file_url(&resolved))
}

/// CLI loader arguments resolve relative to the startup directory.
pub fn register_cli(ctx: &Ctx<'_>, loaders: &[String]) -> Result<()> {
    use rquickjs::IntoJs;
    let parent = super::resolver::path_or_url_to_file_url("");
    for specifier in loaders {
        let args = Rest(vec![
            specifier.as_str().into_js(ctx)?,
            parent.as_str().into_js(ctx)?,
        ]);
        if let Err(err) = register(ctx.clone(), args) {
            if !err.is_exception() {
                return Err(err);
            }
            let value = ctx.catch();
            // Only the CLI renders remote errors through a local Error.
            // Programmatic register() must retain the original exception type.
            if let Some(remote) = value.as_exception() {
                let name = remote.get::<_, String>("name")?;
                if name != "Error" && !remote.contains_key("code")? {
                    let ctor: Constructor = ctx.globals().get("Error")?;
                    let local: Object = ctor.construct((remote.get::<_, String>("message")?,))?;
                    local.set("name", name)?;
                    local.set("stack", remote.get::<_, Value>("stack")?)?;
                    if remote.contains_key("cause")? {
                        local.set("cause", remote.get::<_, Value>("cause")?)?;
                    }
                    return Err(ctx.throw(local.into_value()));
                }
            }
            return Err(ctx.throw(value));
        }
    }
    Ok(())
}

/// JS `module.register(specifier[, parentURL][, options])`.
pub fn register<'js>(ctx: Ctx<'js>, args: Rest<Value<'js>>) -> Result<()> {
    let spec_val = args
        .0
        .first()
        .cloned()
        .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
    let specifier = if spec_val.is_undefined() {
        "undefined".to_string()
    } else if let Some(s) = spec_val.as_string() {
        s.to_string()?
    } else if let Some(obj) = spec_val.as_object() {
        if let Ok(href) = obj.get::<_, String>("href") {
            href
        } else {
            return Err(throw_code(
                &ctx,
                "TypeError",
                "ERR_UNSUPPORTED_RESOLVE_REQUEST",
                "Failed to resolve module specifier from \"data:\": Invalid relative URL or base scheme is not hierarchical.",
            ));
        }
    } else {
        format!("{spec_val:?}")
    };

    let mut parent_url_opt: Option<String> = None;
    let mut options_val: Option<Object<'js>> = None;

    if let Some(arg2) = args.0.get(1) {
        if !arg2.is_undefined() && !arg2.is_null() {
            if let Some(s) = arg2.as_string() {
                parent_url_opt = Some(s.to_string()?);
            } else if let Some(obj) = arg2.as_object() {
                if let Ok(href) = obj.get::<_, String>("href") {
                    parent_url_opt = Some(href);
                } else {
                    options_val = Some(obj.clone());
                }
            } else {
                return Err(throw_code(
                    &ctx,
                    "TypeError",
                    "ERR_UNSUPPORTED_RESOLVE_REQUEST",
                    &format!(
                        "Failed to resolve module specifier \"{specifier}\": Invalid relative URL or base scheme is not hierarchical."
                    ),
                ));
            }
        }
    }
    if let Some(arg3) = args.0.get(2) {
        if !arg3.is_undefined() && !arg3.is_null() {
            let obj = arg3.as_object().ok_or_else(|| {
                throw_code(
                    &ctx,
                    "TypeError",
                    "ERR_INVALID_ARG_TYPE",
                    "The \"options\" argument must be of type object",
                )
            })?;
            options_val = Some(obj.clone());
        }
    }

    if let Some(ref opts) = options_val {
        if parent_url_opt.is_none() {
            if let Ok(pu) = opts.get::<_, Value>("parentURL") {
                if !pu.is_undefined() && !pu.is_null() {
                    parent_url_opt = Some(js_value_to_url_string(&ctx, &pu, "options.parentURL")?);
                }
            }
        }
    }

    let parent_url = parent_url_opt.unwrap_or_else(|| "data:".to_string());
    // Existing resolve hooks participate in registration, including for
    // bare names whose parent is supplied by the caller.
    let hook_url = if ctx
        .userdata::<RefCell<ModuleHookState>>()
        .is_some_and(|s| s.borrow().hooks.iter().any(|h| h.resolve.is_some()))
    {
        super::resolver::module_hook_resolve(&ctx, &specifier, &parent_url)?.2
    } else {
        resolve_specifier_against_parent(&ctx, &specifier, &parent_url)?
    };

    let (data_val, transfer_val) = if let Some(ref opts) = options_val {
        let data = opts
            .get::<_, Value>("data")
            .unwrap_or_else(|_| Value::new_undefined(ctx.clone()));
        let transfer = opts.get::<_, Value>("transferList").ok();
        (data, transfer)
    } else {
        (Value::new_undefined(ctx.clone()), None)
    };

    let data_wire = if let Some(tv) = transfer_val.filter(|v| !v.is_undefined() && !v.is_null()) {
        let transfer_opts = Object::new(ctx.clone())?;
        transfer_opts.set("transfer", tv)?;
        serialize(&ctx, data_val, Opt(Some(transfer_opts)))?
    } else {
        serialize(&ctx, data_val, Opt(None))?
    };

    if ctx.userdata::<InternalLoader>().is_some() {
        // --require runs inside the worker as well. A registration from a
        // preload belongs to this registry and must not start another worker.
        let dispatch: Function = ctx.globals().get("__lexeDispatchLoader")?;
        let run: Function = dispatch.get("run")?;
        let promise: rquickjs::Promise =
            run.call(("register", hook_url, deserialize(&ctx, &data_wire)?))?;
        promise.finish::<()>()?;
        return Ok(());
    }
    let client = ensure_worker_client(&ctx)?;
    let capabilities = invoke(&ctx, &client, "register", hook_url, data_wire)?;
    let bridge = |kind: &'static str| -> Result<Option<Function<'js>>> {
        if !capabilities.get::<_, bool>(kind)? {
            return Ok(None);
        }
        let client = client.clone();
        Ok(Some(Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, input: String, context: Object<'js>| {
                let data = serialize(&ctx, context.into_value(), Opt(None))?;
                invoke(&ctx, &client, kind, input, data)
            },
        )?))
    };
    let hook = Hook {
        resolve: bridge("resolve")?,
        load: bridge("load")?,
    };
    let binding = ctx
        .userdata::<RefCell<ModuleHookState>>()
        .ok_or_else(|| Exception::throw_reference(&ctx, "ModuleHookState missing"))?;
    let mut state = binding.borrow_mut();
    if hook.load.is_some() && state.imported_cjs.is_none() {
        state.imported_cjs = Some(rquickjs::Symbol::new(ctx.clone())?);
    }
    // Sync hooks wrap the entire asynchronous chain irrespective of the
    // order in which the two kinds of hooks were registered.
    if let Some(i) = state.hook_ids.iter().position(|id| *id == 0) {
        state.hooks[i] = hook;
    } else {
        state.hooks.push(hook);
        state.hook_ids.push(0);
    }
    Ok(())
}

fn invoke<'js>(
    ctx: &Ctx<'js>,
    client: &HooksWorkerClient,
    kind: &'static str,
    input: String,
    data: CloneWirePayload,
) -> Result<Object<'js>> {
    let (reply, receive) = std_mpsc::sync_channel(1);
    client
        .tx
        .send(HooksRequest::Invoke {
            kind,
            input,
            data,
            reply,
        })
        .map_err(|_| Exception::throw_message(ctx, "Module hooks worker channel closed"))?;
    match receive
        .recv()
        .map_err(|_| Exception::throw_message(ctx, "Module hooks worker terminated"))?
    {
        HookResponse::Complete {
            success,
            value,
            code,
        } => {
            let value = deserialize(ctx, &value)?;
            if !success {
                if let (Some(error), Some(code)) = (value.as_object(), code) {
                    lexe_utils::error::set_code(error, &code)?;
                }
                return Err(ctx.throw(value));
            }
            value
                .into_object()
                .ok_or_else(|| Exception::throw_type(ctx, "Expected a loader result object"))
        },
        HookResponse::Error(message) => Err(Exception::throw_message(ctx, &message)),
        HookResponse::Unsettled => {
            unsafe {
                rquickjs::qjs::JS_ThrowUnsettledImport(ctx.as_raw().as_ptr());
            }
            Err(rquickjs::Error::Exception)
        },
    }
}
