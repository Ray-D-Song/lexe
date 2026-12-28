// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use std::{
    collections::HashMap,
    ffi::c_void,
    mem::MaybeUninit,
    ptr::{self, NonNull},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
};

use lexe_utils::event_loop::{register_runtime_cleanup, rt_key_from_ptr};
use rquickjs::{
    atom::PredefinedAtom,
    class::Trace,
    function::{Opt, This},
    object::Property,
    qjs, Class, Ctx, Error, Exception, Function, JsLifetime, Object, Result, Value,
};

use crate::{
    errors::{
        into_raw_value, make_dynamic_import_missing_error, throw_invalid_arg_type,
        throw_invalid_arg_value, transfer_exception, VmPrimordials,
    },
    interrupt,
};

#[derive(Clone, Copy)]
struct SendCtxPtr(*mut qjs::JSContext);
unsafe impl Send for SendCtxPtr {}

type WasmInitFn = fn(&Ctx<'_>) -> Result<()>;
static WASM_INITIALIZER: OnceLock<WasmInitFn> = OnceLock::new();

pub fn set_wasm_initializer(init: WasmInitFn) {
    let _ = WASM_INITIALIZER.set(init);
}

#[derive(Clone)]
pub struct ContextMeta {
    pub raw_ctx: *mut qjs::JSContext,
    pub alive: Arc<AtomicBool>,
    pub microtask_mode_after_eval: bool,
}

unsafe impl Send for ContextMeta {}

#[derive(JsLifetime, Trace)]
#[rquickjs::class]
struct CustomImportBinding<'js> {
    missing_flag: bool,
    callback: Function<'js>,
    referencing: Value<'js>,
}

pub enum DynamicImportSpec<'js> {
    Missing,
    MainContextDefaultLoader,
    Custom {
        callback: Function<'js>,
        referencing: Value<'js>,
    },
}

// The sandbox owns its realm through a GC-visible private field. The
// native lookup table only borrows the pointer. Never call JS or take the
// runtime registry lock from the QuickJS finalizer.
#[derive(JsLifetime, Trace)]
#[rquickjs::class]
struct RealmLifetime {
    id: u64,
    #[qjs(skip_trace)]
    alive: Arc<AtomicBool>,
    #[qjs(skip_trace)]
    retired: Arc<Mutex<Vec<u64>>>,
}

impl Drop for RealmLifetime {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        self.retired.lock().unwrap().push(self.id);
    }
}

pub struct RuntimeVmState {
    main_ctx: SendCtxPtr,
    weak_map: qjs::JSValue,
    wm_get: qjs::JSValue,
    wm_set: qjs::JSValue,
    dont_contextify_sym: qjs::JSValue,
    default_loader_sym: qjs::JSValue,
    main_object_proto: qjs::JSValue,
    promise_unwrap_helper: qjs::JSValue,
    module_unwrap_fn: Option<qjs::JSValue>,
    next_context_id: u64,
    retired: Arc<Mutex<Vec<u64>>>,
    warned_measure: bool,
    warned_loader: bool,
    next_module_id: u64,
    child_contexts: HashMap<u64, ContextMeta>,
    // Each context numbers its anonymous vm modules independently.
    child_ctx_ptrs: HashMap<usize, u64>,
}

unsafe impl Send for RuntimeVmState {}

fn runtime_states() -> &'static Mutex<HashMap<usize, RuntimeVmState>> {
    static STATES: OnceLock<Mutex<HashMap<usize, RuntimeVmState>>> = OnceLock::new();
    STATES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cleanup_runtime_vm_state(rt_ptr: *mut c_void) {
    let rt = rt_ptr as *mut qjs::JSRuntime;
    interrupt::clear_runtime_interrupts(rt);
    unsafe {
        qjs::JS_SetDynamicImportHook(rt, None, ptr::null_mut());
    }

    let removed = runtime_states().lock().unwrap().remove(&(rt as usize));
    let Some(mut state) = removed else {
        return;
    };

    unsafe {
        if let Some(unwrap_fn) = state.module_unwrap_fn.take() {
            qjs::JS_FreeValueRT(rt, unwrap_fn);
        }
        qjs::JS_FreeValueRT(rt, state.weak_map);
        qjs::JS_FreeValueRT(rt, state.wm_get);
        qjs::JS_FreeValueRT(rt, state.wm_set);
        qjs::JS_FreeValueRT(rt, state.dont_contextify_sym);
        qjs::JS_FreeValueRT(rt, state.default_loader_sym);
        qjs::JS_FreeValueRT(rt, state.main_object_proto);
        qjs::JS_FreeValueRT(rt, state.promise_unwrap_helper);

        for (_, child) in state.child_contexts.drain() {
            child.alive.store(false, Ordering::SeqCst);
        }
    }
}

pub fn ensure_runtime_state(ctx: &Ctx<'_>) -> Result<*mut qjs::JSRuntime> {
    VmPrimordials::init_if_needed(ctx)?;
    let raw_ctx = ctx.as_raw().as_ptr();
    let rt = unsafe { qjs::JS_GetRuntime(raw_ctx) };
    let rt_key = rt as usize;

    {
        let states = runtime_states().lock().unwrap();
        if states.contains_key(&rt_key) {
            return Ok(rt);
        }
    }

    let helpers: Function = ctx.eval(
        r#"(host => {
            const wm = new WeakMap();
            const set = WeakMap.prototype.set;
            const contexts = host.vmContexts = new Map();
            let unnamed = 0;
            const finalized = new FinalizationRegistry(id => {
                contexts.delete(id);
                host.vmEvent?.("executionContextDestroyed", { executionContextId: id });
            });
            // Private fields work on frozen objects and proxies without
            // invoking sandbox traps. A WeakMap value pointing back to its
            // key through the global proxy would retain that key in QuickJS.
            class Owner extends class { constructor(target) { return target; } } {
                #realm;
                constructor(target, realm) { super(target); this.#realm = realm; }
            }
            return {
                wm,
                wmGet: WeakMap.prototype.get,
                wmSet(sandbox, id, realm, name, origin) {
                    new Owner(sandbox, realm);
                    set.call(wm, sandbox, id);
                    const context = { id: id + 1, name: name ?? "VM Context " + (++unnamed),
                                      origin, auxData: { isDefault: false } };
                    contexts.set(context.id, context);
                    finalized.register(realm, context.id);
                    realm.debuggerStatement = (url, line, column, fn) =>
                        host.debuggerStatement?.(url, line, column, fn, context.id);
                    host.vmEvent?.("executionContextCreated", { context });
                },
                dontContextify: Symbol("vm_context_no_contextify"),
                defaultLoader: Symbol("vm_dynamic_import_main_context_default"),
                objectProto: Object.prototype,
                promiseUnwrap: (res, unwrapFn, sourcePhase) => {
                    const promise = Promise.resolve(res);
                    if (sourcePhase) return promise.then(() => {
                        throw new SyntaxError("Source phase import object is not defined for module");
                    });
                    return unwrapFn ? promise.then(unwrapFn) : promise;
                },
            };
        })"#,
    )?;
    let helpers: Object = helpers.call((lexe_utils::ctx::host_data(ctx)?,))?;

    let weak_map = into_raw_value(helpers.get::<_, Value>("wm")?);
    let wm_get = into_raw_value(helpers.get::<_, Value>("wmGet")?);
    let wm_set = into_raw_value(helpers.get::<_, Value>("wmSet")?);
    let dont_contextify_sym = into_raw_value(helpers.get::<_, Value>("dontContextify")?);
    let default_loader_sym = into_raw_value(helpers.get::<_, Value>("defaultLoader")?);
    let main_object_proto = into_raw_value(helpers.get::<_, Value>("objectProto")?);
    let promise_unwrap_helper = into_raw_value(helpers.get::<_, Value>("promiseUnwrap")?);

    let mut states = runtime_states().lock().unwrap();
    if states.contains_key(&rt_key) {
        unsafe {
            qjs::JS_FreeValueRT(rt, weak_map);
            qjs::JS_FreeValueRT(rt, wm_get);
            qjs::JS_FreeValueRT(rt, wm_set);
            qjs::JS_FreeValueRT(rt, dont_contextify_sym);
            qjs::JS_FreeValueRT(rt, default_loader_sym);
            qjs::JS_FreeValueRT(rt, main_object_proto);
            qjs::JS_FreeValueRT(rt, promise_unwrap_helper);
        }
        return Ok(rt);
    }

    register_runtime_cleanup(rt_key_from_ptr(rt as *mut c_void), cleanup_runtime_vm_state);
    unsafe {
        qjs::JS_SetDynamicImportHook(rt, Some(vm_dynamic_import_hook), rt as *mut c_void);
    }

    states.insert(
        rt_key,
        RuntimeVmState {
            main_ctx: SendCtxPtr(raw_ctx),
            weak_map,
            wm_get,
            wm_set,
            dont_contextify_sym,
            default_loader_sym,
            main_object_proto,
            promise_unwrap_helper,
            module_unwrap_fn: None,
            next_context_id: 1,
            retired: Arc::default(),
            warned_measure: false,
            warned_loader: false,
            next_module_id: 0,
            child_contexts: HashMap::new(),
            child_ctx_ptrs: HashMap::new(),
        },
    );
    Ok(rt)
}

pub fn alloc_module_id(ctx: &Ctx<'_>, target: *mut qjs::JSContext) -> Result<u64> {
    let rt = ensure_runtime_state(ctx)?;
    let mut states = runtime_states().lock().unwrap();
    let state = states.get_mut(&(rt as usize)).ok_or(Error::Unknown)?;
    let next = state
        .child_ctx_ptrs
        .get_mut(&(target as usize))
        .unwrap_or(&mut state.next_module_id);
    let id = *next;
    *next += 1;
    Ok(id)
}

pub fn set_module_unwrap_fn(ctx: &Ctx<'_>, func: Function<'_>) -> Result<()> {
    let rt = ensure_runtime_state(ctx)?;
    let raw = into_raw_value(func.into_value());
    let mut states = runtime_states().lock().unwrap();
    let state = states.get_mut(&(rt as usize)).ok_or(Error::Unknown)?;
    if let Some(prev) = state.module_unwrap_fn.replace(raw) {
        unsafe {
            qjs::JS_FreeValueRT(rt, prev);
        }
    }
    Ok(())
}

pub fn is_dont_contextify_symbol(ctx: &Ctx<'_>, val: &Value<'_>) -> Result<bool> {
    let rt = ensure_runtime_state(ctx)?;
    let states = runtime_states().lock().unwrap();
    let state = states.get(&(rt as usize)).ok_or(Error::Unknown)?;
    let sym = state.dont_contextify_sym;
    unsafe {
        let b = qjs::JS_IsStrictEqual(ctx.as_raw().as_ptr(), val.as_raw(), sym);
        Ok(b)
    }
}

pub fn is_default_loader_symbol(ctx: &Ctx<'_>, val: &Value<'_>) -> Result<bool> {
    let rt = ensure_runtime_state(ctx)?;
    let states = runtime_states().lock().unwrap();
    let state = states.get(&(rt as usize)).ok_or(Error::Unknown)?;
    let sym = state.default_loader_sym;
    unsafe {
        let b = qjs::JS_IsStrictEqual(ctx.as_raw().as_ptr(), val.as_raw(), sym);
        Ok(b)
    }
}

pub fn build_constants<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    let rt = ensure_runtime_state(ctx)?;
    let (dont_sym, loader_sym) = {
        let states = runtime_states().lock().unwrap();
        let state = states.get(&(rt as usize)).ok_or(Error::Unknown)?;
        unsafe {
            (
                Value::from_raw(
                    ctx.clone(),
                    qjs::JS_DupValue(ctx.as_raw().as_ptr(), state.dont_contextify_sym),
                ),
                Value::from_raw(
                    ctx.clone(),
                    qjs::JS_DupValue(ctx.as_raw().as_ptr(), state.default_loader_sym),
                ),
            )
        }
    };

    let obj = unsafe {
        let raw = qjs::JS_NewObjectProto(
            ctx.as_raw().as_ptr(),
            into_raw_value(Value::new_null(ctx.clone())),
        );
        Object::from_value(Value::from_raw(ctx.clone(), raw))
    }?;
    obj.prop(
        "USE_MAIN_CONTEXT_DEFAULT_LOADER",
        Property::from(loader_sym).enumerable(),
    )?;
    obj.prop("DONT_CONTEXTIFY", Property::from(dont_sym).enumerable())?;
    let freeze: Function<'_> = ctx.eval("Object.freeze")?;
    let frozen: Object<'_> = freeze.call((obj,))?;
    Ok(frozen)
}

pub fn is_non_function_object(val: &Value<'_>) -> bool {
    val.is_object() && !val.is_null() && !val.is_function()
}

fn lookup_context_id(ctx: &Ctx<'_>, obj: &Value<'_>) -> Result<Option<u64>> {
    let rt = ensure_runtime_state(ctx)?;
    let (wm, wm_get) = {
        let states = runtime_states().lock().unwrap();
        let state = states.get(&(rt as usize)).ok_or(Error::Unknown)?;
        (state.weak_map, state.wm_get)
    };
    let mut arg = obj.as_raw();
    let res = unsafe { qjs::JS_Call(ctx.as_raw().as_ptr(), wm_get, wm, 1, &mut arg) };
    let val = unsafe { Value::from_raw(ctx.clone(), res) };
    if val.is_undefined() {
        return Ok(None);
    }
    if let Some(num) = val.as_number() {
        if num >= 1.0 && num.is_finite() {
            return Ok(Some(num as u64));
        }
    }
    Ok(None)
}

fn store_context_id<'js>(
    ctx: &Ctx<'js>,
    obj: &Value<'js>,
    id: u64,
    realm: Object<'js>,
    opts: CreateContextOptions,
) -> Result<()> {
    let rt = ensure_runtime_state(ctx)?;
    let setter = {
        let states = runtime_states().lock().unwrap();
        let state = states.get(&(rt as usize)).ok_or(Error::Unknown)?;
        unsafe { qjs::JS_DupValue(ctx.as_raw().as_ptr(), state.wm_set) }
    };
    let setter = unsafe { Value::from_raw(ctx.clone(), setter) }
        .into_function()
        .ok_or(Error::Unknown)?;
    setter.call((obj.clone(), id, realm, opts.name, opts.origin))
}

pub fn lookup_context_meta(ctx: &Ctx<'_>, obj: &Value<'_>) -> Result<Option<ContextMeta>> {
    let Some(id) = lookup_context_id(ctx, obj)? else {
        return Ok(None);
    };
    let rt = ensure_runtime_state(ctx)?;
    let states = runtime_states().lock().unwrap();
    let state = states.get(&(rt as usize)).ok_or(Error::Unknown)?;
    Ok(state
        .child_contexts
        .get(&id)
        .filter(|meta| meta.alive.load(Ordering::Acquire))
        .cloned())
}

pub fn is_context_js<'js>(ctx: Ctx<'js>, sandbox: Opt<Value<'js>>) -> Result<bool> {
    let val = sandbox
        .0
        .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
    is_context_impl(ctx, val)
}

pub fn is_context_impl<'js>(ctx: Ctx<'js>, sandbox: Value<'js>) -> Result<bool> {
    if !is_non_function_object(&sandbox) {
        return Err(throw_invalid_arg_type(
            &ctx,
            "object",
            "of type object",
            &sandbox,
        ));
    }
    Ok(lookup_context_id(&ctx, &sandbox)?.is_some())
}

pub fn move_port_to_context_js<'js>(
    ctx: Ctx<'js>,
    sandbox: Value<'js>,
    factory_script: String,
    bridge: Value<'js>,
) -> Result<Value<'js>> {
    if !is_non_function_object(&sandbox) {
        return Err(throw_invalid_arg_type(
            &ctx,
            "contextifiedSandbox",
            "must be an object",
            &sandbox,
        ));
    }
    let Some(meta) = lookup_context_meta(&ctx, &sandbox)? else {
        return Err(throw_invalid_arg_type(
            &ctx,
            "contextifiedSandbox",
            "must be a vm.Context",
            &sandbox,
        ));
    };
    if !meta.alive.load(Ordering::Acquire) {
        return Err(Exception::throw_type(&ctx, "VM context has been disposed"));
    }
    let target_ctx = unsafe { Ctx::from_raw(NonNull::new_unchecked(meta.raw_ctx)) };
    let factory: Function = target_ctx
        .eval(factory_script)
        .map_err(|_| unsafe { transfer_exception(meta.raw_ctx, &ctx) })?;
    let bridge_raw = into_raw_value(bridge);
    let bridge_in_target: Value = unsafe { Value::from_raw(target_ctx.clone(), bridge_raw) };
    // A vm sandbox has no global DOMException. Construct a clone error
    // using its native class so the prototype chain belongs to that realm.
    fn clone_error<'js>(ctx: Ctx<'js>, message: String) -> Result<Value<'js>> {
        lexe_utils::error::new_dom_exception(&ctx, &message, "DataCloneError")
    }
    let clone_error = Function::new(target_ctx.clone(), clone_error)
        .map_err(|_| unsafe { transfer_exception(meta.raw_ctx, &ctx) })?;
    let port_val: Value = factory
        .call((bridge_in_target, clone_error))
        .map_err(|_| unsafe { transfer_exception(meta.raw_ctx, &ctx) })?;
    let port_raw = into_raw_value(port_val);
    Ok(unsafe { Value::from_raw(ctx, port_raw) })
}

#[derive(Default)]
pub struct CreateContextOptions {
    pub name: Option<String>,
    pub origin: String,
    pub codegen_strings: bool,
    pub codegen_wasm: bool,
    pub microtask_mode_after_eval: bool,
}

impl Default for CreateContextOptionsInternal {
    fn default() -> Self {
        Self {
            name: None,
            origin: String::new(),
            codegen_strings: true,
            codegen_wasm: true,
            microtask_mode_after_eval: false,
        }
    }
}

struct CreateContextOptionsInternal {
    name: Option<String>,
    origin: String,
    codegen_strings: bool,
    codegen_wasm: bool,
    microtask_mode_after_eval: bool,
}

pub fn parse_create_context_options(
    ctx: &Ctx<'_>,
    options: Option<Value<'_>>,
    prefix: &str,
) -> Result<CreateContextOptions> {
    let mut parsed = CreateContextOptionsInternal::default();
    if let Some(opts_val) = options {
        if !opts_val.is_undefined() {
            if !is_non_function_object(&opts_val) {
                return Err(throw_invalid_arg_type(
                    ctx,
                    "options",
                    "of type object",
                    &opts_val,
                ));
            }
            let opts = opts_val.as_object().unwrap();

            let name_key = if prefix.is_empty() {
                "name"
            } else {
                "contextName"
            };
            let name_val: Value = opts.get(name_key)?;
            if !name_val.is_undefined() {
                let s = name_val.as_string().ok_or_else(|| {
                    throw_invalid_arg_type(
                        ctx,
                        &format!("options.{name_key}"),
                        "of type string",
                        &name_val,
                    )
                })?;
                parsed.name = Some(s.to_string()?);
            }

            let origin_key = if prefix.is_empty() {
                "origin"
            } else {
                "contextOrigin"
            };
            let origin_val: Value = opts.get(origin_key)?;
            if !origin_val.is_undefined() {
                let s = origin_val.as_string().ok_or_else(|| {
                    throw_invalid_arg_type(
                        ctx,
                        &format!("options.{origin_key}"),
                        "of type string",
                        &origin_val,
                    )
                })?;
                parsed.origin = s.to_string()?;
            }

            let cg_key = if prefix.is_empty() {
                "codeGeneration"
            } else {
                "contextCodeGeneration"
            };
            let cg_val: Value = opts.get(cg_key)?;
            if !cg_val.is_undefined() {
                if !is_non_function_object(&cg_val) {
                    return Err(throw_invalid_arg_type(
                        ctx,
                        &format!("options.{cg_key}"),
                        "of type object",
                        &cg_val,
                    ));
                }
                let cg = cg_val.as_object().unwrap();
                let strings_val: Value = cg.get("strings")?;
                if !strings_val.is_undefined() {
                    parsed.codegen_strings = strings_val.as_bool().ok_or_else(|| {
                        throw_invalid_arg_type(
                            ctx,
                            &format!("options.{cg_key}.strings"),
                            "of type boolean",
                            &strings_val,
                        )
                    })?;
                }
                let wasm_val: Value = cg.get("wasm")?;
                if !wasm_val.is_undefined() {
                    parsed.codegen_wasm = wasm_val.as_bool().ok_or_else(|| {
                        throw_invalid_arg_type(
                            ctx,
                            &format!("options.{cg_key}.wasm"),
                            "of type boolean",
                            &wasm_val,
                        )
                    })?;
                }
            }

            let mt_val: Value = opts.get("microtaskMode")?;
            if !mt_val.is_undefined() {
                let s = mt_val.as_string().ok_or_else(|| {
                    throw_invalid_arg_type(ctx, "options.microtaskMode", "of type string", &mt_val)
                })?;
                let mode = s.to_string()?;
                match mode.as_str() {
                    "afterEvaluate" => parsed.microtask_mode_after_eval = true,
                    "explicit" => parsed.microtask_mode_after_eval = false,
                    _ => {
                        return Err(throw_invalid_arg_value(
                            ctx,
                            "options.microtaskMode",
                            &format!("{mode:?}"),
                            "must be 'afterEvaluate'",
                        ));
                    },
                }
            }
        }
    }

    Ok(CreateContextOptions {
        name: parsed.name,
        origin: parsed.origin,
        codegen_strings: parsed.codegen_strings,
        codegen_wasm: parsed.codegen_wasm,
        microtask_mode_after_eval: parsed.microtask_mode_after_eval,
    })
}

pub fn create_context_js<'js>(
    ctx: Ctx<'js>,
    context_object: Opt<Value<'js>>,
    options: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    create_context_impl(ctx, context_object.0, options.0)
}

pub fn create_context_impl<'js>(
    ctx: Ctx<'js>,
    context_object: Option<Value<'js>>,
    options: Option<Value<'js>>,
) -> Result<Value<'js>> {
    create_context_with_prefix(&ctx, context_object, options, "")
}

pub fn create_context_with_prefix<'js>(
    ctx: &Ctx<'js>,
    context_object: Option<Value<'js>>,
    options: Option<Value<'js>>,
    option_prefix: &str,
) -> Result<Value<'js>> {
    let rt = ensure_runtime_state(ctx)?;
    let opts = parse_create_context_options(ctx, options.clone(), option_prefix)?;

    let (sandbox, is_dont_contextify) = match context_object {
        None => (Object::new(ctx.clone())?.into_value(), false),
        Some(v) if v.is_undefined() => (Object::new(ctx.clone())?.into_value(), false),
        Some(v) if is_dont_contextify_symbol(ctx, &v)? => (v, true),
        Some(v) => {
            if !is_non_function_object(&v) {
                return Err(throw_invalid_arg_type(
                    ctx,
                    "contextObject",
                    "an object",
                    &v,
                ));
            }
            if lookup_context_id(ctx, &v)?.is_some() {
                return Ok(v);
            }
            (v, false)
        },
    };

    // Indirect eval has no referencing script. Its loader belongs to the
    // context itself, even when eval is invoked by a later promise job.
    let import = if option_prefix.is_empty() {
        if let Some(options) = options.as_ref().and_then(Value::as_object) {
            let option = options.get("importModuleDynamically")?;
            let spec = parse_dynamic_import_option(
                ctx,
                &option,
                &sandbox,
                "options.importModuleDynamically",
            )?;
            Some(import_binding(ctx, spec, true)?)
        } else {
            None
        }
    } else {
        None
    };
    let child_raw = unsafe { qjs::JS_NewContext(rt) };
    let Some(child_nonnull) = NonNull::new(child_raw) else {
        return Err(Error::Allocation);
    };
    let child_ctx = unsafe { Ctx::from_raw(child_nonnull) };
    // from_raw duplicates the reference. Hold the construction root only
    // through child_ctx, including all early-return paths.
    unsafe { qjs::JS_FreeContext(child_raw) };

    let install = install_child_globals(&child_ctx, opts.codegen_wasm).and_then(|()| {
        if let Some(binding) = import {
            let host = unsafe { qjs::JS_GetContextHostData(child_raw) };
            if unsafe { qjs::JS_IsException(host) } {
                return Err(Error::Exception);
            }
            let host = unsafe { Value::from_raw(ctx.clone(), host) };
            host.as_object()
                .ok_or(Error::Unknown)?
                .set("vmImport", binding)?;
        }
        Ok(())
    });
    if let Err(err) = install {
        let transferred = if matches!(err, Error::Exception) {
            unsafe { transfer_exception(child_raw, ctx) }
        } else {
            err
        };
        return Err(transferred);
    }

    let child_host = lexe_utils::ctx::host_data(&child_ctx)?;
    // Keep an intrinsic function as a traced edge to its creation realm,
    // independent of user mutations of the global object.
    child_host.set("realm", child_ctx.eval::<Function, _>("(() => {})")?)?;
    let returned_obj: Value<'js> = if is_dont_contextify {
        let global_raw = unsafe { qjs::JS_GetGlobalObject(child_raw) };
        unsafe { Value::from_raw(ctx.clone(), global_raw) }
    } else {
        let host_proto_raw = {
            let states = runtime_states().lock().unwrap();
            states.get(&(rt as usize)).unwrap().main_object_proto
        };
        let proxy_res = install_proxy_global(ctx, &child_ctx, &sandbox, host_proto_raw);
        let proxy_raw = match proxy_res {
            Ok(raw) => raw,
            Err(err) => {
                return Err(err);
            },
        };
        unsafe {
            // JS_SetGlobalObject frees the previous global_obj and takes ownership of proxy_raw.
            qjs::JS_SetGlobalObject(child_raw, proxy_raw);
        }
        sandbox
    };

    if !opts.codegen_strings {
        unsafe {
            qjs::JS_SetCodegenFromStrings(child_raw, false);
        }
    }

    let alive = Arc::new(AtomicBool::new(true));
    let (id, retired) = {
        let mut states = runtime_states().lock().unwrap();
        let state = states.get_mut(&(rt as usize)).ok_or(Error::Unknown)?;
        for old_id in state.retired.lock().unwrap().drain(..) {
            if let Some(child) = state.child_contexts.remove(&old_id) {
                state.child_ctx_ptrs.remove(&(child.raw_ctx as usize));
            }
        }
        let id = state.next_context_id;
        state.next_context_id += 1;
        let meta = ContextMeta {
            raw_ctx: child_raw,
            alive: alive.clone(),
            microtask_mode_after_eval: opts.microtask_mode_after_eval,
        };
        state.child_contexts.insert(id, meta);
        state.child_ctx_ptrs.insert(child_raw as usize, 0);
        (id, state.retired.clone())
    };
    let guard = RealmLifetime { id, alive, retired };
    let realm = unsafe { Value::from_raw(ctx.clone(), into_raw_value(child_host.into_value())) };
    let realm = realm.into_object().ok_or(Error::Unknown)?;
    // Class prototypes are cached per runtime. Register on the parent so
    // the first child cannot accidentally become the prototype's owner.
    realm.set("lifetime", Class::instance(ctx.clone(), guard)?)?;
    store_context_id(ctx, &returned_obj, id, realm, opts)?;

    Ok(returned_obj)
}

pub(crate) fn install_child_globals(child_ctx: &Ctx<'_>, codegen_wasm: bool) -> Result<()> {
    lexe_process::configure_proto(child_ctx)?;
    lexe_utils::atomics::install(child_ctx)?;
    #[cfg(feature = "lexe_intl")]
    lexe_intl::init(child_ctx)?;
    // Context consoles have no output sink until one is provided by the
    // sandbox. Create the functions inside this realm, with no host references.
    child_ctx.eval::<(), _>(r#"(() => {
        delete globalThis[Symbol.toStringTag];
        for (const key of ["performance", "queueMicrotask", "DOMException", "atob", "btoa", "InternalError"])
            delete globalThis[key];
        const makeConsole = () => {
            const sink = {};
            for (const name of [
                "debug", "error", "info", "log", "warn", "dir", "dirxml", "table", "trace",
                "group", "groupCollapsed", "groupEnd", "clear", "count", "countReset", "assert",
                "profile", "profileEnd", "time", "timeLog", "timeEnd", "timeStamp"
            ]) {
                sink[name] = { [name]() {} }[name];
            }
            sink.context = () => makeConsole();
            sink.createTask = () => ({ run(callback) { return callback(); } });
            Object.defineProperty(sink, Symbol.toStringTag, { value: "console", configurable: true });
            return sink;
        };
        Object.defineProperty(globalThis, "console", {
            value: makeConsole(), writable: true, configurable: true
        });
    })()"#)?;

    if let Some(wasm_init) = WASM_INITIALIZER.get() {
        wasm_init(child_ctx)?;
        let _: () = child_ctx.eval(
            r#"(() => {
                const desc = Reflect.getOwnPropertyDescriptor(globalThis, "WebAssembly");
                if (desc && desc.configurable) {
                    Reflect.defineProperty(globalThis, "WebAssembly", {
                        value: desc.value,
                        writable: desc.writable,
                        enumerable: false,
                        configurable: desc.configurable,
                    });
                }
            })()"#,
        )?;
    } else if !codegen_wasm {
        let _: () = child_ctx.eval(
            r#"(() => {
                class CompileError extends Error { constructor(m) { super(m); this.name = "CompileError"; } }
                class LinkError extends Error { constructor(m) { super(m); this.name = "LinkError"; } }
                class RuntimeError extends Error { constructor(m) { super(m); this.name = "RuntimeError"; } }
                const wa = {
                    CompileError,
                    LinkError,
                    RuntimeError,
                    Module: function() { throw new CompileError("WebAssembly.Module(): Wasm code generation disallowed by embedder"); },
                    validate: () => true,
                    compile: () => Promise.reject(new CompileError("WebAssembly.compile(): Wasm code generation disallowed by embedder")),
                    instantiate: () => Promise.reject(new CompileError("WebAssembly.instantiate(): Wasm code generation disallowed by embedder")),
                    compileStreaming: () => Promise.reject(new CompileError("WebAssembly.compileStreaming(): Wasm code generation disallowed by embedder")),
                    instantiateStreaming: () => Promise.reject(new CompileError("WebAssembly.instantiateStreaming(): Wasm code generation disallowed by embedder")),
                };
                Object.defineProperty(wa, Symbol.toStringTag, { value: "WebAssembly", configurable: true });
                Object.defineProperty(globalThis, "WebAssembly", { value: wa, writable: true, enumerable: false, configurable: true });
            })()"#,
        )?;
        return Ok(());
    }

    if !codegen_wasm {
        let _: () = child_ctx.eval(
            r#"(() => {
                const wa = globalThis.WebAssembly;
                if (!wa) return;
                const CompileError = wa.CompileError || Error;
                const OrigModule = wa.Module;
                const origInstantiate = wa.instantiate;
                const errMsg = (fnName) => `WebAssembly.${fnName}(): Wasm code generation disallowed by embedder`;
                function DisallowedModule() {
                    throw new CompileError(errMsg("Module"));
                }
                if (OrigModule && OrigModule.prototype) {
                    DisallowedModule.prototype = OrigModule.prototype;
                }
                if (OrigModule && typeof OrigModule.exports === "function") {
                    DisallowedModule.exports = OrigModule.exports;
                }
                if (OrigModule && typeof OrigModule.imports === "function") {
                    DisallowedModule.imports = OrigModule.imports;
                }
                if (OrigModule && typeof OrigModule.customSections === "function") {
                    DisallowedModule.customSections = OrigModule.customSections;
                }
                wa.Module = DisallowedModule;
                wa.compile = () => Promise.reject(new CompileError(errMsg("compile")));
                wa.compileStreaming = () => Promise.reject(new CompileError(errMsg("compileStreaming")));
                wa.instantiate = function(modOrBytes, imports) {
                    if (OrigModule && modOrBytes instanceof OrigModule) {
                        return origInstantiate.call(wa, modOrBytes, imports);
                    }
                    return Promise.reject(new CompileError(errMsg("instantiate")));
                };
                wa.instantiateStreaming = () => Promise.reject(new CompileError(errMsg("instantiateStreaming")));
            })()"#,
        )?;
    }

    Ok(())
}

fn install_proxy_global<'parent, 'child>(
    parent_ctx: &Ctx<'parent>,
    child_ctx: &Ctx<'child>,
    sandbox: &Value<'parent>,
    host_proto_raw: qjs::JSValue,
) -> Result<qjs::JSValue> {
    let setup_res: Result<Function<'child>> = child_ctx.eval(
        r#"(function __lexe_vm_setup(rawGlobal, sandbox, hostObjectProto, host) {
            const childObjectProto = Object.prototype;
            const ChildSet = Set;
            const setHas = Set.prototype.has;
            const setAdd = Set.prototype.add;
            const hasOwn = Function.prototype.call.bind(Object.prototype.hasOwnProperty);
            const rGet = Reflect.get;
            const rSet = Reflect.set;
            const rHas = Reflect.has;
            const rDesc = Reflect.getOwnPropertyDescriptor;
            const rDef = Reflect.defineProperty;
            const rDel = Reflect.deleteProperty;
            const rOwnKeys = Reflect.ownKeys;
            const rIsExt = Reflect.isExtensible;
            const rPrevExt = Reflect.preventExtensions;
            const rGetProto = Reflect.getPrototypeOf;
            const rSetProto = Reflect.setPrototypeOf;

            function findSandboxProtoOwner(prop) {
                let cur = rGetProto(sandbox);
                while (cur !== null && cur !== hostObjectProto && cur !== childObjectProto) {
                    if (hasOwn(cur, prop)) return cur;
                    cur = rGetProto(cur);
                }
                return null;
            }

            const declarations = new ChildSet();
            host.vmBinding = (key, declare) => {
                if (declare) setAdd.call(declarations, key);
                return !declare && findSandboxProtoOwner(key) !== null;
            };
            let proxy;
            proxy = new Proxy(rawGlobal, {
                get(target, prop, receiver) {
                    const rawDesc = rDesc(rawGlobal, prop);
                    if (rawDesc && !rawDesc.configurable && !rawDesc.writable && !rawDesc.get && !rawDesc.set) {
                        return rawDesc.value;
                    }
                    if (hasOwn(sandbox, prop)) {
                        const value = rGet(sandbox, prop, receiver === proxy ? sandbox : receiver);
                        return value === sandbox ? proxy : value;
                    }
                    if (rawDesc) {
                        if (rawDesc.get || rawDesc.set) {
                            return rGet(rawGlobal, prop, receiver === proxy ? rawGlobal : receiver);
                        }
                        return rawDesc.value;
                    }
                    const owner = findSandboxProtoOwner(prop);
                    if (owner !== null) {
                        const value = rGet(owner, prop, receiver === proxy ? sandbox : receiver);
                        return value === sandbox ? proxy : value;
                    }
                    return rGet(rawGlobal, prop, receiver === proxy ? rawGlobal : receiver);
                },
                set(target, prop, value, receiver) {
                    const rawDesc = rDesc(rawGlobal, prop);
                    if (rawDesc && !rawDesc.configurable) {
                        if (!rawDesc.writable && !rawDesc.set) {
                            return false;
                        }
                        return rSet(rawGlobal, prop, value, receiver === proxy ? rawGlobal : receiver);
                    }
                    return rSet(sandbox, prop, value, receiver === proxy ? sandbox : receiver);
                },
                has(target, prop) {
                    if (hasOwn(sandbox, prop) || hasOwn(rawGlobal, prop)) {
                        return true;
                    }
                    return rHas(rawGlobal, prop);
                },
                getOwnPropertyDescriptor(target, prop) {
                    const rawDesc = rDesc(rawGlobal, prop);
                    if (rawDesc && !rawDesc.configurable) {
                        const sbDesc = rDesc(sandbox, prop);
                        if (sbDesc && !sbDesc.configurable && sbDesc.writable && rawDesc.writable) {
                            rDef(rawGlobal, prop, sbDesc);
                            return sbDesc;
                        }
                        return rawDesc;
                    }
                    const sbDesc = rDesc(sandbox, prop);
                    if (sbDesc !== undefined) {
                        if (!sbDesc.configurable && rIsExt(rawGlobal)) {
                            rDef(rawGlobal, prop, sbDesc);
                        }
                        return sbDesc;
                    }
                    return rawDesc;
                },
                defineProperty(target, prop, desc) {
                    const rawDesc = rDesc(rawGlobal, prop);
                    if (rawDesc && !rawDesc.configurable) {
                        return rDef(rawGlobal, prop, desc);
                    }
                    const ok = rDef(sandbox, prop, desc);
                    if (ok) {
                        const finalDesc = rDesc(sandbox, prop);
                        if (finalDesc && !finalDesc.configurable && rIsExt(rawGlobal)) {
                            rDef(rawGlobal, prop, finalDesc);
                        }
                    }
                    return ok;
                },
                deleteProperty(target, prop) {
                    const rawDesc = rDesc(rawGlobal, prop);
                    if (rawDesc && !rawDesc.configurable) {
                        return false;
                    }
                    if (setHas.call(declarations, prop)) {
                        // Deleting the outer property must not erase the
                        // realm's non-deletable var binding.
                        const desc = rDesc(sandbox, prop);
                        if (desc && desc.configurable) {
                            rDel(sandbox, prop);
                            rDef(rawGlobal, prop, { ...desc, configurable: false });
                        }
                        return false;
                    }
                    let ok = true;
                    if (hasOwn(sandbox, prop)) {
                        ok = rDel(sandbox, prop);
                    }
                    if (ok && rawDesc) {
                        ok = rDel(rawGlobal, prop);
                    }
                    return ok;
                },
                ownKeys(target) {
                    const seen = new ChildSet();
                    const out = [];
                    let i = 0;
                    const sbKeys = rOwnKeys(sandbox);
                    for (let j = 0; j < sbKeys.length; j++) {
                        const k = sbKeys[j];
                        if (!setHas.call(seen, k)) {
                            setAdd.call(seen, k);
                            out[i++] = k;
                        }
                    }
                    const rawKeys = rOwnKeys(rawGlobal);
                    for (let j = 0; j < rawKeys.length; j++) {
                        const k = rawKeys[j];
                        if (!setHas.call(seen, k)) {
                            setAdd.call(seen, k);
                            out[i++] = k;
                        }
                    }
                    return out;
                },
                getPrototypeOf() {
                    return rGetProto(rawGlobal);
                },
                setPrototypeOf(target, proto) {
                    return rSetProto(rawGlobal, proto);
                },
                isExtensible() {
                    return rIsExt(rawGlobal);
                },
                preventExtensions() {
                    if (rIsExt(rawGlobal)) {
                        const sbKeys = rOwnKeys(sandbox);
                        for (let j = 0; j < sbKeys.length; j++) {
                            const k = sbKeys[j];
                            const d = rDesc(sandbox, k);
                            if (d && !d.configurable && !rDesc(rawGlobal, k)) {
                                rDef(rawGlobal, k, d);
                            }
                        }
                    }
                    const a = rPrevExt(sandbox);
                    const b = rPrevExt(rawGlobal);
                    return a && b;
                },
            });

            rDef(rawGlobal, "globalThis", {
                value: proxy,
                writable: true,
                enumerable: false,
                configurable: true,
            });
            return proxy;
        })"#,
    );

    let setup_fn = match setup_res {
        Ok(f) => f,
        Err(Error::Exception) => {
            return Err(unsafe { transfer_exception(child_ctx.as_raw().as_ptr(), parent_ctx) })
        },
        Err(e) => return Err(e),
    };

    let child_raw = child_ctx.as_raw().as_ptr();
    let raw_global_val =
        unsafe { Value::from_raw(child_ctx.clone(), qjs::JS_GetGlobalObject(child_raw)) };
    let sb_dup = unsafe {
        Value::from_raw(
            child_ctx.clone(),
            qjs::JS_DupValue(child_raw, sandbox.as_raw()),
        )
    };
    let proto_dup = unsafe {
        Value::from_raw(
            child_ctx.clone(),
            qjs::JS_DupValue(child_raw, host_proto_raw),
        )
    };

    let host = unsafe { qjs::JS_GetContextHostData(child_raw) };
    if unsafe { qjs::JS_IsException(host) } {
        return Err(unsafe { transfer_exception(child_raw, parent_ctx) });
    }
    let host = unsafe { Value::from_raw(child_ctx.clone(), host) };
    let res = setup_fn.call::<_, Value<'child>>((raw_global_val, sb_dup, proto_dup, host));
    match res {
        Ok(proxy_val) => Ok(into_raw_value(proxy_val)),
        Err(Error::Exception) => Err(unsafe { transfer_exception(child_raw, parent_ctx) }),
        Err(e) => Err(e),
    }
}

pub fn drain_child_microtasks_if_needed(
    parent_ctx: &Ctx<'_>,
    target_ctx: *mut qjs::JSContext,
    after_eval: bool,
    guard: &interrupt::InterruptGuard,
) -> Result<()> {
    if !after_eval {
        return Ok(());
    }
    let rt = unsafe { qjs::JS_GetRuntime(target_ctx) };
    loop {
        let rc = unsafe { qjs::JS_ExecutePendingJobForContext(rt, target_ctx) };
        if let Some(err) = unsafe { guard.map_triggered_error(target_ctx, parent_ctx, after_eval) }
        {
            return Err(err);
        }
        if rc == 0 {
            return Ok(());
        }
        if rc < 0 {
            return Err(unsafe { transfer_exception(target_ctx, parent_ctx) });
        }
    }
}

fn warn_experimental(
    ctx: &Ctx<'_>,
    feature: &str,
    slot: fn(&mut RuntimeVmState) -> &mut bool,
) -> Result<()> {
    let rt = ensure_runtime_state(ctx)?;
    {
        let mut states = runtime_states().lock().unwrap();
        let state = states.get_mut(&(rt as usize)).ok_or(Error::Unknown)?;
        if std::mem::replace(slot(state), true) {
            return Ok(());
        }
    }
    if let Some(process) = ctx.globals().get::<_, Option<Object>>("process")? {
        if let Some(warn) = process.get::<_, Option<Function>>("emitWarning")? {
            let message =
                format!("vm.{feature} is an experimental feature and might change at any time");
            warn.call::<_, ()>((This(process), message, "ExperimentalWarning"))?;
        }
    }
    Ok(())
}

pub fn measure_memory_js<'js>(ctx: Ctx<'js>, options: Opt<Value<'js>>) -> Result<Value<'js>> {
    measure_memory_impl(ctx, options.0)
}

pub fn measure_memory_impl<'js>(ctx: Ctx<'js>, options: Option<Value<'js>>) -> Result<Value<'js>> {
    let rt = ensure_runtime_state(&ctx)?;
    warn_experimental(&ctx, "measureMemory", |state| &mut state.warned_measure)?;
    let mut mode = "summary".to_string();
    let mut eager = false;

    if let Some(opts_val) = options {
        if !opts_val.is_undefined() {
            if !is_non_function_object(&opts_val) {
                return Err(throw_invalid_arg_type(
                    &ctx,
                    "options",
                    "of type object",
                    &opts_val,
                ));
            }
            let opts = opts_val.as_object().unwrap();
            let mode_val: Value = opts.get("mode")?;
            if !mode_val.is_undefined() {
                let s = mode_val.as_string().ok_or_else(|| {
                    throw_invalid_arg_type(&ctx, "options.mode", "of type string", &mode_val)
                })?;
                mode = s.to_string()?;
                if mode != "summary" && mode != "detailed" {
                    return Err(throw_invalid_arg_value(
                        &ctx,
                        "options.mode",
                        &format!("{mode:?}"),
                        "must be 'summary' or 'detailed'",
                    ));
                }
            }
            let exec_val: Value = opts.get("execution")?;
            if !exec_val.is_undefined() {
                let s = exec_val.as_string().ok_or_else(|| {
                    throw_invalid_arg_type(&ctx, "options.execution", "of type string", &exec_val)
                })?;
                let exec = s.to_string()?;
                match exec.as_str() {
                    "default" => eager = false,
                    "eager" => eager = true,
                    _ => {
                        return Err(throw_invalid_arg_value(
                            &ctx,
                            "options.execution",
                            &format!("{exec:?}"),
                            "must be 'default' or 'eager'",
                        ));
                    },
                }
            }
        }
    }

    if eager {
        unsafe { qjs::JS_RunGC(rt) };
    }

    let mut usage = MaybeUninit::<qjs::JSMemoryUsage>::uninit();
    unsafe { qjs::JS_ComputeMemoryUsage(rt, usage.as_mut_ptr()) };
    let usage = unsafe { usage.assume_init() };
    let estimate = (usage.memory_used_size.max(0)) as f64;

    let make_mem = |est: f64, shared: f64| -> Result<Object<'js>> {
        let obj = Object::new(ctx.clone())?;
        obj.set("jsMemoryEstimate", est)?;
        obj.set("jsMemoryRange", vec![est, est + shared])?;
        Ok(obj)
    };

    let result = Object::new(ctx.clone())?;
    result.set("total", make_mem(estimate, 0.0)?)?;
    if mode == "detailed" {
        let mut realms = vec![ctx.as_raw().as_ptr()];
        {
            let states = runtime_states().lock().unwrap();
            let state = states.get(&(rt as usize)).ok_or(Error::Unknown)?;
            if state.main_ctx.0 != realms[0] {
                realms.push(state.main_ctx.0);
            }
            let mut children: Vec<_> = state.child_contexts.iter().collect();
            children.sort_unstable_by_key(|(id, _)| **id);
            for (_, child) in children {
                if child.raw_ctx != realms[0] && child.alive.load(Ordering::Acquire) {
                    realms.push(child.raw_ctx);
                }
            }
        }
        let mut sizes = vec![0_i64; realms.len()];
        // Live contexts are pinned by the current JS turn. No GC or JS
        // runs between collecting the pointers and the native scan.
        if !unsafe {
            qjs::JS_ComputeRealmSizes(
                rt,
                realms.as_ptr(),
                realms.len() as qjs::size_t,
                sizes.as_mut_ptr(),
            )
        } {
            return Err(Error::Allocation);
        }
        let shared = (estimate - sizes.iter().sum::<i64>() as f64).max(0.0);
        result.set("current", make_mem(sizes[0] as f64, shared)?)?;
        let other = sizes[1..]
            .iter()
            .map(|n| make_mem(*n as f64, shared))
            .collect::<Result<Vec<_>>>()?;
        result.set("other", other)?;
    }
    let wasm = Object::new(ctx.clone())?;
    wasm.set("code", 0.0_f64)?;
    wasm.set("metadata", 0.0_f64)?;
    result.set("WebAssembly", wasm)?;

    let promise_ctor: Object<'_> = ctx.globals().get(PredefinedAtom::Promise)?;
    let resolve_fn: Function<'_> = promise_ctor.get("resolve")?;
    let promise: Value<'_> = resolve_fn.call((This(promise_ctor), result))?;
    Ok(promise)
}

pub fn parse_dynamic_import_option<'js>(
    ctx: &Ctx<'js>,
    val: &Value<'js>,
    referencing: &Value<'js>,
    prop_name: &str,
) -> Result<DynamicImportSpec<'js>> {
    if val.is_undefined() {
        return Ok(DynamicImportSpec::Missing);
    }
    if is_default_loader_symbol(ctx, val)? {
        return Ok(DynamicImportSpec::MainContextDefaultLoader);
    }
    if let Some(f) = val.clone().into_function() {
        return Ok(DynamicImportSpec::Custom {
            callback: f,
            referencing: referencing.clone(),
        });
    }
    Err(throw_invalid_arg_type(
        ctx,
        prop_name,
        "of type function or vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER",
        val,
    ))
}

// The bytecode owns the callback and its referrer. Both participate in GC,
// including the cycle when compileFunction is itself the referrer.
pub fn import_binding<'js>(
    ctx: &Ctx<'js>,
    spec: DynamicImportSpec<'js>,
    require_flag: bool,
) -> Result<Value<'js>> {
    ensure_runtime_state(ctx)?;
    match spec {
        DynamicImportSpec::Missing => Ok(Value::new_null(ctx.clone())),
        DynamicImportSpec::MainContextDefaultLoader => {
            warn_experimental(ctx, "USE_MAIN_CONTEXT_DEFAULT_LOADER", |state| {
                &mut state.warned_loader
            })?;
            Ok(Value::new_bool(ctx.clone(), true))
        },
        DynamicImportSpec::Custom {
            callback,
            referencing,
        } => Ok(Class::instance(
            ctx.clone(),
            CustomImportBinding {
                missing_flag: require_flag
                    && !lexe_process::has_exec_flag("--experimental-vm-modules"),
                callback,
                referencing,
            },
        )?
        .into_value()),
    }
}

enum ResolvedHookAction {
    NotHandled,
    Missing,
    DefaultLoader {
        main_ctx: *mut qjs::JSContext,
    },
    Custom {
        callback: qjs::JSValue,
        referencing: qjs::JSValue,
        cb_ctx: *mut qjs::JSContext,
        promise_unwrap_helper: qjs::JSValue,
        module_unwrap_fn: Option<qjs::JSValue>,
    },
}

unsafe extern "C" fn vm_dynamic_import_hook(
    ctx: *mut qjs::JSContext,
    binding: qjs::JSValue,
    specifier: qjs::JSValue,
    attributes: qjs::JSValue,
    source_phase: bool,
    loader_ctx: *mut *mut qjs::JSContext,
    opaque: *mut c_void,
) -> qjs::JSValue {
    let rt = opaque as *mut qjs::JSRuntime;
    let caller_ctx = Ctx::from_raw(NonNull::new_unchecked(ctx));
    let binding = Value::from_raw(caller_ctx.clone(), qjs::JS_DupValue(ctx, binding));
    let custom = binding
        .as_object()
        .and_then(Class::<CustomImportBinding>::from_object);
    if custom
        .as_ref()
        .is_some_and(|binding| binding.borrow().missing_flag)
    {
        let err = crate::errors::make_coded_error(
            &caller_ctx,
            crate::errors::ErrorKind::TypeError,
            Some("ERR_VM_DYNAMIC_IMPORT_CALLBACK_MISSING_FLAG"),
            "A dynamic import callback was invoked without --experimental-vm-modules",
        );
        return qjs::JS_Throw(ctx, into_raw_value(err));
    }
    let action = {
        let states = runtime_states().lock().unwrap();
        let Some(state) = states.get(&(rt as usize)) else {
            return qjs::JS_UNINITIALIZED;
        };
        if let Some(custom) = custom.as_ref() {
            let hook = custom.borrow();
            let cb_ctx = hook.callback.ctx().as_raw().as_ptr();
            ResolvedHookAction::Custom {
                callback: qjs::JS_DupValue(cb_ctx, hook.callback.as_raw()),
                referencing: qjs::JS_DupValue(cb_ctx, hook.referencing.as_raw()),
                cb_ctx,
                promise_unwrap_helper: qjs::JS_DupValue(cb_ctx, state.promise_unwrap_helper),
                module_unwrap_fn: state.module_unwrap_fn.map(|f| qjs::JS_DupValue(cb_ctx, f)),
            }
        } else if binding.as_bool() == Some(true) {
            ResolvedHookAction::DefaultLoader {
                main_ctx: state.main_ctx.0,
            }
        } else if !binding.is_undefined() || state.child_ctx_ptrs.contains_key(&(ctx as usize)) {
            ResolvedHookAction::Missing
        } else {
            ResolvedHookAction::NotHandled
        }
    };

    match action {
        ResolvedHookAction::NotHandled => qjs::JS_UNINITIALIZED,
        ResolvedHookAction::Missing => {
            let err = make_dynamic_import_missing_error(&caller_ctx);
            qjs::JS_Throw(ctx, into_raw_value(err));
            qjs::JS_EXCEPTION
        },
        ResolvedHookAction::DefaultLoader { main_ctx } => {
            // Reuse QuickJS's original import job. Calling import() again
            // from a helper would replace the script's filename with its own.
            *loader_ctx = main_ctx;
            qjs::JS_UNINITIALIZED
        },
        ResolvedHookAction::Custom {
            callback,
            referencing,
            cb_ctx,
            promise_unwrap_helper,
            module_unwrap_fn,
        } => {
            let attrs_arg = if qjs::JS_VALUE_GET_NORM_TAG(attributes) == qjs::JS_TAG_UNDEFINED {
                qjs::JS_NewObjectProto(
                    cb_ctx,
                    into_raw_value(Value::new_null(Ctx::from_raw(NonNull::new_unchecked(
                        cb_ctx,
                    )))),
                )
            } else {
                qjs::JS_DupValue(cb_ctx, attributes)
            };
            let spec_dup = qjs::JS_DupValue(cb_ctx, specifier);
            let phase = if source_phase {
                c"source"
            } else {
                c"evaluation"
            };
            let phase = qjs::JS_NewStringLen(
                cb_ctx,
                phase.as_ptr(),
                phase.to_bytes().len() as qjs::size_t,
            );
            let mut args = [spec_dup, referencing, attrs_arg, phase];
            let res = if qjs::JS_IsException(phase) || qjs::JS_IsException(attrs_arg) {
                qjs::JS_EXCEPTION
            } else {
                qjs::JS_Call(cb_ctx, callback, qjs::JS_UNDEFINED, 4, args.as_mut_ptr())
            };
            qjs::JS_FreeValue(cb_ctx, phase);
            qjs::JS_FreeValue(cb_ctx, callback);
            qjs::JS_FreeValue(cb_ctx, spec_dup);
            qjs::JS_FreeValue(cb_ctx, referencing);
            qjs::JS_FreeValue(cb_ctx, attrs_arg);

            if qjs::JS_VALUE_GET_NORM_TAG(res) == qjs::JS_TAG_EXCEPTION {
                qjs::JS_FreeValue(cb_ctx, res);
                qjs::JS_FreeValue(cb_ctx, promise_unwrap_helper);
                if let Some(ufn) = module_unwrap_fn {
                    qjs::JS_FreeValue(cb_ctx, ufn);
                }
                if cb_ctx != ctx {
                    let exc = qjs::JS_GetException(cb_ctx);
                    qjs::JS_Throw(ctx, exc);
                }
                return qjs::JS_EXCEPTION;
            }

            let ufn_arg = module_unwrap_fn.unwrap_or(qjs::JS_UNDEFINED);
            let mut wrap_args = [
                res,
                ufn_arg,
                if source_phase {
                    qjs::JS_TRUE
                } else {
                    qjs::JS_FALSE
                },
            ];
            let wrapped = qjs::JS_Call(
                cb_ctx,
                promise_unwrap_helper,
                qjs::JS_UNDEFINED,
                3,
                wrap_args.as_mut_ptr(),
            );
            qjs::JS_FreeValue(cb_ctx, res);
            qjs::JS_FreeValue(cb_ctx, ufn_arg);
            qjs::JS_FreeValue(cb_ctx, promise_unwrap_helper);
            if qjs::JS_VALUE_GET_NORM_TAG(wrapped) == qjs::JS_TAG_EXCEPTION {
                qjs::JS_FreeValue(cb_ctx, wrapped);
                if cb_ctx != ctx {
                    let exc = qjs::JS_GetException(cb_ctx);
                    qjs::JS_Throw(ctx, exc);
                }
                return qjs::JS_EXCEPTION;
            }
            wrapped
        },
    }
}
