// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
mod idle;
pub use idle::IdleTimeout;

use std::{
    cell::Cell,
    collections::HashMap,
    pin::{pin, Pin},
    ptr::NonNull,
    rc::Rc,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::Duration,
};

use lexe_context::CtxExtension;
use lexe_hooking::{allocate_hook_resource_id, init_async_resource};
pub use lexe_hooking::{invoke_async_hook, HookType};
use lexe_utils::{
    event_loop::{self, EventLoopRef},
    module::{export_default, ModuleInfo},
    object::ObjectExt,
    provider::ProviderType,
};
use once_cell::sync::Lazy;
use rquickjs::{
    class::Trace,
    module::{Declarations, Exports, ModuleDef},
    prelude::{Func, Opt},
    qjs, CatchResultExt, Class, Ctx, Exception, Function, IntoJs, JsLifetime, Object, Persistent,
    Result, Symbol, Value,
};
use tokio::{
    select,
    sync::Notify,
    time::{Instant, Sleep},
};

static TIMER_ID: AtomicUsize = AtomicUsize::new(1);
static RT_TIMER_STATE: Lazy<Mutex<Vec<RuntimeTimerState>>> = Lazy::new(|| Mutex::new(Vec::new()));

pub struct RuntimeTimerState {
    timers: HashMap<usize, Timeout>,
    rt: *mut qjs::JSRuntime,
    running: bool,
    deadline: Instant,
    notify: Rc<Notify>,
    /// hook_id of the timer whose callback is currently executing (0 = none).
    /// Lets `clear_timeout_interval` detect a self-clear inside the callback
    /// and defer destroy until after After, matching Node's lifecycle order
    /// (init → before → after → destroy).
    executing_hook_id: usize,
}
impl RuntimeTimerState {
    fn new(rt: *mut qjs::JSRuntime) -> Self {
        let deadline = Instant::now() + Duration::from_secs(86400 * 365 * 30);
        Self {
            timers: Default::default(),
            rt,
            deadline,
            running: false,
            notify: Default::default(),
            executing_hook_id: 0,
        }
    }
}

unsafe impl Send for RuntimeTimerState {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Pending,
    Fired,
    Cancelled,
}

struct Timeout {
    callback: Persistent<Function<'static>>,
    deadline: Instant,
    raw_ctx: NonNull<qjs::JSContext>,
    hook_id: usize,
    repeating: bool,
    interval: u64,
    // Shared only within this runtime. Numeric clears must permanently
    // disable refresh even after the timer leaves the pending queue.
    status: Rc<Cell<Status>>,
    immediate: bool,
    loop_ref: Arc<EventLoopRef>,
}

/// Node-compatible `Timeout` handle returned from `setTimeout` / `setInterval`.
#[rquickjs::class]
pub struct TimerHandle<'js> {
    id: usize,
    rt: RtKey,
    loop_ref: Arc<EventLoopRef>,
    /// GC-traced JS callback so `refresh()` can re-arm a fired one-shot timer without
    /// leaking a `Persistent` root across isolate teardown.
    callback: Option<Function<'js>>,
    interval: u64,
    repeating: bool,
    referenced: bool,
    status: Rc<Cell<Status>>,
}

type RtKey = usize;

unsafe impl<'js> JsLifetime<'js> for TimerHandle<'js> {
    type Changed<'to> = TimerHandle<'to>;
}

impl<'js> Trace<'js> for TimerHandle<'js> {
    fn trace<'a>(&self, tracer: rquickjs::class::Tracer<'a, 'js>) {
        if let Some(cb) = &self.callback {
            tracer.mark(cb);
        }
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> TimerHandle<'js> {
    #[qjs(rename = "ref")]
    pub fn js_ref(this: rquickjs::prelude::This<Class<'js, Self>>) -> Class<'js, Self> {
        {
            let mut h = this.borrow_mut();
            h.referenced = true;
            set_timer_referenced(h.rt, h.id, true);
        }
        this.0
    }

    pub fn unref(this: rquickjs::prelude::This<Class<'js, Self>>) -> Class<'js, Self> {
        {
            let mut h = this.borrow_mut();
            h.referenced = false;
            set_timer_referenced(h.rt, h.id, false);
        }
        this.0
    }

    #[qjs(get, rename = "_destroyed")]
    pub fn destroyed(&self) -> bool {
        self.status.get() != Status::Pending
    }

    #[qjs(rename = "hasRef")]
    pub fn has_ref(&self) -> bool {
        self.referenced
    }

    pub fn refresh(
        this: rquickjs::prelude::This<Class<'js, Self>>,
        ctx: Ctx<'js>,
    ) -> Result<Class<'js, Self>> {
        let (id, rt_key, interval, repeating, referenced, status, callback, loop_ref) = {
            let h = this.borrow();
            (
                h.id,
                h.rt,
                h.interval,
                h.repeating,
                h.referenced,
                h.status.clone(),
                h.callback.clone(),
                h.loop_ref.clone(),
            )
        };
        if status.get() == Status::Cancelled || loop_ref.is_stopping() {
            return Ok(this.0);
        }

        let rt_ptr = rt_key as *mut qjs::JSRuntime;
        let now = Instant::now();
        let new_deadline = now + Duration::from_millis(interval);

        {
            let mut rt_timers = RT_TIMER_STATE.lock().unwrap();
            let state = get_timer_state(&mut rt_timers, rt_ptr);
            if let Some(timeout) = state.timers.get_mut(&id) {
                timeout.deadline = new_deadline;
                state.deadline = state.deadline.min(new_deadline);
                state.notify.notify_one();
                return Ok(this.0);
            }
        }

        // One-shot timer already fired; re-arm using the same ID and settings.
        let Some(cb) = callback else {
            return Ok(this.0);
        };

        let hook_id = allocate_hook_resource_id();
        let persistent_cb = Persistent::<Function>::save(&ctx, cb);
        if referenced {
            loop_ref.reference();
        } else {
            loop_ref.unreference();
        }

        status.set(Status::Pending);
        let timeout = Timeout {
            deadline: new_deadline,
            callback: persistent_cb,
            raw_ctx: ctx.as_raw(),
            hook_id,
            repeating,
            interval,
            status: status.clone(),
            immediate: false,
            loop_ref,
        };

        let mut rt_timer = RT_TIMER_STATE.lock().unwrap();
        let state = get_timer_state(&mut rt_timer, rt_ptr);
        state.timers.insert(id, timeout);
        if state.running {
            if new_deadline < state.deadline {
                state.deadline = new_deadline;
                state.notify.notify_one();
            }
        } else if should_keep_timer_loop(state, rt_key) {
            state.running = true;
            let timer_abort = state.notify.clone();
            drop(rt_timer);
            create_spawn_loop(rt_ptr, &ctx, timer_abort, new_deadline)?;
            init_async_resource(&ctx, "Timeout", hook_id, this.0.clone().into_value())?;
            return Ok(this.0);
        }
        drop(rt_timer);
        init_async_resource(&ctx, "Timeout", hook_id, this.0.clone().into_value())?;
        Ok(this.0)
    }

    pub fn close(
        this: rquickjs::prelude::This<Class<'js, Self>>,
        ctx: Ctx<'js>,
    ) -> Result<Class<'js, Self>> {
        let val = this.0.clone().into_value();
        clear_timeout_interval(ctx, Opt(Some(val)), false)?;
        Ok(this.0)
    }

    #[qjs(rename = "valueOf")]
    pub fn value_of(&self) -> f64 {
        self.id as f64
    }
}

/// Node-compatible `Immediate` handle returned from `setImmediate`.
#[derive(rquickjs::JsLifetime)]
#[rquickjs::class]
pub struct ImmediateHandle {
    status: Rc<Cell<Status>>,
    id: usize,
    rt: RtKey,
    loop_ref: Arc<EventLoopRef>,
}

unsafe impl Send for ImmediateHandle {}

impl Trace<'_> for ImmediateHandle {
    fn trace<'a>(&self, _tracer: rquickjs::class::Tracer<'a, '_>) {}
}

#[rquickjs::methods(rename_all = "camelCase")]
impl ImmediateHandle {
    #[qjs(rename = "ref")]
    pub fn js_ref(this: rquickjs::prelude::This<Class<'_, Self>>) -> Class<'_, Self> {
        set_timer_referenced(this.borrow().rt, this.borrow().id, true);
        this.0
    }

    pub fn unref(this: rquickjs::prelude::This<Class<'_, Self>>) -> Class<'_, Self> {
        set_timer_referenced(this.borrow().rt, this.borrow().id, false);
        this.0
    }

    #[qjs(get, rename = "_destroyed")]
    pub fn destroyed(&self) -> bool {
        self.status.get() != Status::Pending
    }

    #[qjs(rename = "hasRef")]
    pub fn has_ref(&self) -> bool {
        self.loop_ref.is_referenced()
    }
}

fn set_timer_referenced(rt: RtKey, id: usize, referenced: bool) {
    let rt_ptr = rt as *mut qjs::JSRuntime;
    let Ok(mut rt_timers) = RT_TIMER_STATE.lock() else {
        return;
    };
    let Some(state) = rt_timers.iter_mut().find(|s| s.rt == rt_ptr) else {
        return;
    };
    if let Some(timeout) = state.timers.get_mut(&id) {
        if referenced {
            timeout.loop_ref.reference();
        } else {
            timeout.loop_ref.unreference();
            state.notify.notify_one();
        }
    }
}

fn timer_id_from_value(value: Value<'_>, immediate: bool) -> Option<usize> {
    if immediate {
        return Class::<ImmediateHandle>::from_value(&value)
            .ok()
            .map(|h| h.borrow().id);
    }
    if let Some(n) = value.as_number() {
        return (n.is_finite() && n > 0.0 && n.fract() == 0.0).then_some(n as usize);
    }
    if let Some(text) = value.as_string() {
        let text = text.to_string().ok()?;
        let id = text.parse::<usize>().ok()?;
        return (text == id.to_string()).then_some(id);
    }
    if let Ok(handle) = Class::<TimerHandle>::from_value(&value) {
        let mut h = handle.borrow_mut();
        h.status.set(Status::Cancelled);
        h.callback = None;
        return Some(h.id);
    }
    None
}

/// Opaque ref/unref controller for pure-JS handles (e.g. `MessagePort`).
#[derive(rquickjs::JsLifetime)]
#[rquickjs::class]
struct LoopRefController {
    inner: Arc<EventLoopRef>,
}

impl Trace<'_> for LoopRefController {
    fn trace<'a>(&self, _tracer: rquickjs::class::Tracer<'a, '_>) {}
}

#[rquickjs::methods]
impl LoopRefController {
    #[qjs(rename = "ref")]
    fn js_ref(this: rquickjs::prelude::This<Class<'_, Self>>) {
        this.borrow().inner.reference();
    }

    fn unref(this: rquickjs::prelude::This<Class<'_, Self>>) {
        this.borrow().inner.unreference();
    }
}

fn create_loop_ref_controller(ctx: Ctx<'_>) -> Result<Class<'_, LoopRefController>> {
    let rt_ptr = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
    let rt_key = event_loop::rt_key_from_ptr(rt_ptr as *mut std::ffi::c_void);
    Class::instance(
        ctx,
        LoopRefController {
            inner: EventLoopRef::new_unreferenced(rt_key),
        },
    )
}

fn queue_microtask<'js>(ctx: Ctx<'js>, cb: Function<'js>) -> Result<()> {
    let uid = allocate_hook_resource_id();
    invoke_async_hook(&ctx, HookType::Init, ProviderType::Microtask, uid)?;

    // Stay on the true microtask queue (cb.defer); wrap for BEFORE/AFTER/destroy.
    let wrap: Function = ctx.eval(
        r#"(function (cb, uid) {
  return function () {
    var inv = globalThis.invokeAsyncHook;
    try {
      if (typeof inv !== "function") return cb();
      inv("before", "", uid);
      try {
        return cb();
      } finally {
        inv("after", "", uid);
      }
    } catch (error) {
      const proc = globalThis[Symbol.for("lexe.process")];
      const fatal = proc?.[Symbol.for("lexe.fatalException")];
      if (!fatal) throw error;
      fatal(error, "uncaughtException");
    } finally {
      if (typeof inv === "function") inv("destroy", "Microtask", uid);
    }
  };
})"#,
    )?;
    let wrapped: Function = wrap.call((cb, uid as f64))?;
    wrapped.defer::<()>(())?;
    Ok(())
}

pub fn set_timeout_interval<'js>(
    ctx: &Ctx<'js>,
    cb: Function<'js>,
    delay: u64,
    provider_type: ProviderType,
    referenced: bool,
) -> Result<Value<'js>> {
    // NOTE: https://noncodersuccess.medium.com/understanding-setimmediate-vs-settimeout-in-node-js-6a3ef8fc02d4
    // If `setImmediate(fn)` and `setTimeout(fn, 0) are queued at the exact same time,
    // `setImmediate(fn) takes precedence in Node.js, regardless of their execution order.
    let is_immediate = matches!(provider_type, ProviderType::Immediate);
    let (repeating, deadline) = match provider_type {
        ProviderType::Immediate => (false, Instant::now()),
        ProviderType::Timeout => (false, Instant::now() + Duration::from_millis(delay)),
        ProviderType::Interval => (true, Instant::now() + Duration::from_millis(delay)),
        _ => {
            return Err(Exception::throw_type(
                ctx,
                "The specified provider type is not supported.",
            ))
        },
    };

    // External timer id (returned to JS, used by clearTimeout) stays a
    // per-module monotonic counter. The async-hooks lifecycle uses a
    // process-wide unique hook_resource_id so it cannot collide with
    // TickObject / Microtask entries in the shared id_map.
    let id = TIMER_ID.fetch_add(1, Ordering::Relaxed);
    let rt_ptr = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
    let rt_key = event_loop::rt_key_from_ptr(rt_ptr as *mut std::ffi::c_void);
    let resource = if is_immediate { "Immediate" } else { "Timeout" };
    let loop_ref = if referenced {
        EventLoopRef::new_referenced_named(rt_key, resource)
    } else {
        EventLoopRef::new_unreferenced_named(rt_key, resource)
    };

    // Exit handlers and pending worker continuations can still run during
    // teardown. Return inert handles without retaining JS callbacks.
    let stopping = loop_ref.is_stopping();
    let status = Rc::new(Cell::new(if stopping {
        Status::Cancelled
    } else {
        Status::Pending
    }));
    let hook_id = allocate_hook_resource_id();
    if stopping {
        loop_ref.unreference();
    } else {
        let callback = Persistent::<Function>::save(ctx, cb.clone());
        let timeout = Timeout {
            deadline,
            callback,
            raw_ctx: ctx.as_raw(),
            hook_id,
            repeating,
            interval: delay,
            status: status.clone(),
            immediate: is_immediate,
            loop_ref: loop_ref.clone(),
        };

        let mut rt_timer = RT_TIMER_STATE.lock().unwrap();
        let state = get_timer_state(&mut rt_timer, rt_ptr);
        state.timers.insert(id, timeout);
        if state.running {
            if deadline <= state.deadline {
                state.deadline = deadline;
                state.notify.notify_one();
            }
        } else if should_keep_timer_loop(state, rt_key) {
            let next_deadline = earliest_timer_deadline(state).unwrap_or(deadline);
            state.running = true;
            state.deadline = next_deadline;
            let timer_abort = state.notify.clone();
            drop(rt_timer);
            create_spawn_loop(rt_ptr, ctx, timer_abort, next_deadline)?;
        } else {
            drop(rt_timer);
        }
    }

    let handle = if is_immediate {
        let handle = Class::instance(
            ctx.clone(),
            ImmediateHandle {
                status,
                id,
                rt: rt_key,
                loop_ref,
            },
        )?;
        handle.into_js(ctx)
    } else {
        let handle = Class::instance(
            ctx.clone(),
            TimerHandle {
                id,
                rt: rt_key,
                loop_ref,
                callback: (!stopping).then_some(cb),
                interval: delay,
                repeating,
                referenced,
                status,
            },
        )?;
        handle.into_js(ctx)
    }?;
    if !stopping {
        // The hook may cancel this handle or recursively create another timer.
        // No timer-state lock can be held while invoking it.
        init_async_resource(ctx, resource, hook_id, handle.clone())?;
    }
    Ok(handle)
}

fn get_timer_state<'a>(
    state_ref: &'a mut MutexGuard<Vec<RuntimeTimerState>>,
    rt: *mut qjs::JSRuntime,
) -> &'a mut RuntimeTimerState {
    let rt_timers = state_ref.iter_mut().find(|state| state.rt == rt);

    rt_timers.expect("timer state is initialized before use")
}

fn earliest_timer_deadline(state: &RuntimeTimerState) -> Option<Instant> {
    state.timers.values().map(|t| t.deadline).min()
}

fn should_keep_timer_loop(state: &RuntimeTimerState, rt_key: RtKey) -> bool {
    let has_timers = !state.timers.is_empty();
    let has_eld = lexe_utils::perf::has_active_eld_samplers(rt_key);
    if !has_timers && !has_eld {
        return false;
    }
    event_loop::has_http_inflight(rt_key) || event_loop::has_refed_handles(rt_key)
}

fn clear_timeout_interval<'js>(ctx: Ctx<'js>, id: Opt<Value<'js>>, immediate: bool) -> Result<()> {
    if let Some(id_val) = id.0 {
        let Some(id) = timer_id_from_value(id_val, immediate) else {
            return Ok(());
        };
        let rt = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
        let mut rt_timers = RT_TIMER_STATE.lock().unwrap();

        let state = get_timer_state(&mut rt_timers, rt);
        if state
            .timers
            .get(&id)
            .is_some_and(|t| t.immediate != immediate)
        {
            return Ok(());
        }
        if let Some(timeout) = state.timers.remove(&id) {
            timeout.status.set(Status::Cancelled);
            timeout.loop_ref.unreference();
            let hook_id = timeout.hook_id;
            let executing = state.executing_hook_id == hook_id;
            state.notify.notify_one();
            drop(rt_timers);
            drop(timeout);
            // A self-cleared interval still needs its async context for After.
            if !executing {
                destroy_timer_hook(&ctx, hook_id);
            }
        }
    }

    Ok(())
}

/// Install public timer globals with Node-compatible rest-arg forwarding and
/// `util.promisify.custom` on `setImmediate`.
const INSTALL_TIMER_WRAPPERS_JS: &str = include_str!("timers.js");

const TIMERS_PROMISES_FACTORY_JS: &str = r#"(function (validators) {
  function invalidType(message) {
    return validators.coded(TypeError, "ERR_INVALID_ARG_TYPE", message);
  }

  function validateOptions(options) {
    if (options === undefined) return {};
    if (options === null || typeof options !== "object" || Array.isArray(options)) {
      throw invalidType('The "options" argument must be an object.');
    }
    const { signal, ref = true } = options;
    if (signal !== undefined &&
        (signal === null || typeof signal !== "object" || typeof signal.aborted !== "boolean")) {
      throw invalidType('The "options.signal" property must be an AbortSignal.');
    }
    if (typeof ref !== "boolean") {
      throw invalidType('The "options.ref" property must be of type boolean.');
    }
    return { signal, ref };
  }

  function abortError(signal) {
    return Object.assign(new Error("The operation was aborted", { cause: signal.reason }),
      { name: "AbortError", code: "ABORT_ERR" });
  }

  function schedule(immediate, delay, value, options) {
    return new Promise((resolve, reject) => {
      if (!immediate && typeof delay !== "number")
        throw validators.invalidType("delay", "of type number", delay);
      const { signal, ref } = validateOptions(options);
      if (signal?.aborted) return reject(abortError(signal));
      function onAbort() {
        if (immediate) globalThis.clearImmediate(id);
        else globalThis.clearTimeout(id);
        reject(abortError(signal));
      }
      function done() {
        signal?.removeEventListener("abort", onAbort);
        resolve(value);
      }
      const id = immediate ? globalThis.setImmediate(done) : globalThis.setTimeout(done, delay);
      if (ref === false) id.unref();
      signal?.addEventListener("abort", onAbort, { once: true, [Symbol.for("lexe.event.resistStop")]: true });
    });
  }

  function setTimeout(delay = 1, value, options) {
    return schedule(false, delay, value, options);
  }

  function setImmediate(value, options) {
    return schedule(true, 0, value, options);
  }

  async function* setInterval(delay = 1, value, options) {
    if (typeof delay !== "number") throw validators.invalidType("delay", "of type number", delay);
    const { signal, ref } = validateOptions(options);
    if (signal?.aborted) throw abortError(signal);
    let ticks = 0;
    let wake;
    function notify() {
      const resolve = wake;
      wake = undefined;
      resolve?.();
    }
    const id = globalThis.setInterval(() => { ticks++; notify(); }, delay);
    function cancel() {
      globalThis.clearInterval(id);
      notify();
    }
    try {
      if (ref === false) id.unref();
      signal?.addEventListener("abort", cancel, { once: true, [Symbol.for("lexe.event.resistStop")]: true });
      while (!signal?.aborted) {
        if (!ticks) await new Promise(resolve => { wake = resolve; });
        // An abort stops the underlying timer immediately. Already queued
        // ticks still belong to the consumer, even while it is suspended.
        while (ticks > 0) {
          ticks--;
          yield value;
        }
      }
      throw abortError(signal);
    } finally {
      globalThis.clearInterval(id);
      signal?.removeEventListener("abort", cancel);
    }
  }

  const kScheduler = Symbol("kScheduler");
  function checkReceiver(receiver) {
    if (!receiver?.[kScheduler])
      throw Object.assign(new TypeError("Value of this must be of type Scheduler"), { code: "ERR_INVALID_THIS" });
  }
  class Scheduler {
    constructor() {
      throw Object.assign(new TypeError("Illegal constructor"), { code: "ERR_ILLEGAL_CONSTRUCTOR" });
    }

    wait(delay, options) {
      checkReceiver(this);
      return setTimeout(delay, undefined, options);
    }

    yield() {
      checkReceiver(this);
      return setImmediate();
    }
  }
  const scheduler = Object.create(Scheduler.prototype);
  scheduler[kScheduler] = true;

  // Extensible CJS export object so Next can assign patched setImmediate.
  return {
    setTimeout,
    setImmediate,
    setInterval,
    scheduler,
  };
})"#;

fn get_or_create_timers_promises<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    let key = Symbol::new_global(ctx.clone(), "__lexeTimersPromises")?;
    let globals = ctx.globals();
    if let Some(existing) = globals.get::<_, Option<Object<'js>>>(key.clone())? {
        return Ok(existing);
    }
    let factory: Function = ctx.eval(TIMERS_PROMISES_FACTORY_JS)?;
    let api: Object = factory.call((lexe_utils::error::validators(ctx)?,))?;
    globals.set(key, api.clone())?;
    Ok(api)
}

pub struct TimersModule;

impl ModuleDef for TimersModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare("setTimeout")?;
        declare.declare("clearTimeout")?;
        declare.declare("setInterval")?;
        declare.declare("clearInterval")?;
        declare.declare("setImmediate")?;
        declare.declare("clearImmediate")?;
        declare.declare("promises")?;
        declare.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        let globals = ctx.globals();
        export_default(ctx, exports, |default| {
            let functions = [
                "setTimeout",
                "clearTimeout",
                "setImmediate",
                "clearImmediate",
                "setInterval",
                "clearInterval",
            ];
            for func_name in functions {
                let function: Function = globals.get(func_name)?;
                default.set(func_name, function)?;
            }
            default.prop(
                "promises",
                rquickjs::object::Accessor::new_get(|ctx: Ctx<'js>| {
                    get_or_create_timers_promises(&ctx)
                })
                .enumerable()
                .configurable(),
            )?;
            Ok(())
        })?;

        Ok(())
    }
}

impl From<TimersModule> for ModuleInfo<TimersModule> {
    fn from(val: TimersModule) -> Self {
        ModuleInfo {
            name: "timers",
            module: val,
        }
    }
}

/// `node:timers/promises` — promise-based timers reusing global schedulers.
pub struct TimersPromisesModule;

impl ModuleDef for TimersPromisesModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare("setTimeout")?;
        declare.declare("setInterval")?;
        declare.declare("setImmediate")?;
        declare.declare("scheduler")?;
        declare.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        let api = get_or_create_timers_promises(ctx)?;

        // Export a single mutable object for both named and default so CJS
        // assignment (Next patches setImmediate) works without freezing.
        let set_timeout: Function = api.get("setTimeout")?;
        let set_interval: Function = api.get("setInterval")?;
        let set_immediate: Function = api.get("setImmediate")?;
        let scheduler: Object = api.get("scheduler")?;

        exports.export("setTimeout", set_timeout)?;
        exports.export("setInterval", set_interval)?;
        exports.export("setImmediate", set_immediate)?;
        exports.export("scheduler", scheduler)?;
        exports.export("default", api)?;
        Ok(())
    }
}

impl From<TimersPromisesModule> for ModuleInfo<TimersPromisesModule> {
    fn from(val: TimersPromisesModule) -> Self {
        ModuleInfo {
            name: "timers/promises",
            module: val,
        }
    }
}

pub fn init<'js>(ctx: &Ctx<'js>) -> Result<()> {
    let rt_ptr = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };

    let mut rt_timers = RT_TIMER_STATE.lock().unwrap();
    rt_timers.push(RuntimeTimerState::new(rt_ptr));
    drop(rt_timers);

    event_loop::register_runtime_cleanup(event_loop::rt_key_from_ptr(rt_ptr.cast()), |rt| {
        // Drop the state's last callback owners outside the registry lock,
        // before QuickJS frees the runtime or reuses its address.
        let _removed = {
            let mut states = RT_TIMER_STATE.lock().unwrap();
            states
                .iter()
                .position(|state| state.rt == rt.cast())
                .map(|i| states.swap_remove(i))
        };
    });
    lexe_utils::perf::set_timer_loop_resume_hook(resume_timer_loop_if_idle);

    let native_set_timeout = Function::new(ctx.clone(), move |ctx, cb, delay: Opt<f64>| {
        let delay = delay.unwrap_or(0.).max(0.) as u64;
        set_timeout_interval(&ctx, cb, delay, ProviderType::Timeout, true)
    })?;
    let native_set_interval = Function::new(ctx.clone(), move |ctx, cb, delay: Opt<f64>| {
        let delay = delay.unwrap_or(0.).max(0.) as u64;
        set_timeout_interval(&ctx, cb, delay, ProviderType::Interval, true)
    })?;
    let native_set_immediate = Function::new(ctx.clone(), move |ctx, cb| {
        set_timeout_interval(&ctx, cb, 0, ProviderType::Immediate, true)
    })?;
    let native_clear = Function::new(ctx.clone(), clear_timeout_interval)?;
    let native_queue_microtask = Function::new(ctx.clone(), queue_microtask)?;

    let mut timer_options = rquickjs::context::EvalOptions::default();
    timer_options.filename = Some("node:internal/timers".into());
    let install: Function = ctx.eval_with_options(INSTALL_TIMER_WRAPPERS_JS, timer_options)?;
    let options = Object::new(ctx.clone())?;
    options.set("validators", lexe_utils::error::validators(ctx)?)?;
    options.set("timeoutProto", Class::<TimerHandle>::prototype(ctx)?)?;
    options.set("immediateProto", Class::<ImmediateHandle>::prototype(ctx)?)?;
    let _: Object = install.call((
        native_set_timeout,
        native_set_interval,
        native_set_immediate,
        native_clear,
        native_queue_microtask,
        Func::from(|ctx: Ctx<'js>| get_or_create_timers_promises(&ctx)),
        options,
    ))?;

    ctx.globals().set(
        "__lexeCreateLoopRefController",
        Func::from(create_loop_ref_controller),
    )?;

    Ok(())
}

#[inline(always)]
fn create_spawn_loop(
    rt: *mut qjs::JSRuntime,
    ctx: &Ctx<'_>,
    timer_abort: Rc<Notify>,
    deadline: Instant,
) -> Result<()> {
    // Register before spawning so worker wakeups cannot arrive before the Notify exists.
    let driver_wake = lexe_utils::driver_poll::driver_notify_for_rt(rt);
    ctx.spawn_exit_simple(async move {
        let mut sleep = pin!(tokio::time::sleep_until(deadline));

        let mut executing_timers: Vec<ExecutingTimer> = Default::default();

        loop {
            // A new immediate is already due. Tokio rounds the first Sleep
            // registration up to a millisecond, which can otherwise let a
            // complete DNS + TCP handshake overtake the check phase.
            if sleep.deadline() > Instant::now() {
                select! {
                    _ = timer_abort.notified() => {},
                    _ = sleep.as_mut() => {}
                    _ = driver_wake.notified() => {}
                }
            }

            // A recursive setImmediate can leave both the sleep and
            // notification ready. Yield on either path so queued I/O and
            // port messages run between batches independently of select order.
            tokio::task::yield_now().await;
            if !poll_timers(rt, &mut executing_timers, Some(&mut sleep), None)? {
                break;
            }
        }
        Ok(())
    });

    Ok(())
}

/// Restart the background timer task when unref timers were parked but HTTP (or refs) needs them.
pub fn resume_timer_loop_if_idle(ctx: &Ctx<'_>) -> Result<()> {
    let rt_ptr = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
    let rt_key = event_loop::rt_key_from_ptr(rt_ptr as *mut std::ffi::c_void);
    let (should_run, deadline, notify) = {
        let mut rt_timer = RT_TIMER_STATE.lock().unwrap();
        let Some(state) = rt_timer.iter_mut().find(|state| state.rt == rt_ptr) else {
            return Ok(());
        };
        if state.running {
            return Ok(());
        }
        if !should_keep_timer_loop(state, rt_key) {
            return Ok(());
        }
        let next_deadline = earliest_timer_deadline(state).unwrap_or(state.deadline);
        state.deadline = next_deadline;
        state.running = true;
        (true, next_deadline, state.notify.clone())
    };
    if should_run {
        create_spawn_loop(rt_ptr, ctx, notify, deadline)?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub struct ExecutingTimer {
    deadline: Instant,
    id: usize,
    hook_id: usize,
}

fn destroy_timer_hook(ctx: &Ctx<'_>, hook_id: usize) {
    if let Ok(Some(func)) = ctx.globals().get_optional::<_, Function>("invokeAsyncHook") {
        let _ = func.call::<_, ()>(("destroy", "Timeout", hook_id));
    }
}

/// RAII guard that clears `executing_hook_id` on drop so an early `?`
/// return from Before/After/callback cannot leave the marker stale.
struct ExecutingGuard {
    rt: *mut qjs::JSRuntime,
}
impl Drop for ExecutingGuard {
    fn drop(&mut self) {
        if let Ok(mut rt_timers) = RT_TIMER_STATE.lock() {
            let state = get_timer_state(&mut rt_timers, self.rt);
            state.executing_hook_id = 0;
        }
    }
}

// Node rearms intervals relative to the callback start on a millisecond
// clock. Keep the original tick boundary: Tokio rounds Sleep deadlines up,
// so adding a whole interval to the exact wake time loses a tick per wake.
// Discard missed ticks after a slow callback instead of firing a burst.
fn next_interval(previous: Instant, now: Instant, interval_ms: u64) -> Instant {
    let elapsed_ms = now.saturating_duration_since(previous).as_millis() as u64;
    previous + Duration::from_millis(elapsed_ms + interval_ms)
}

pub fn poll_timers(
    rt: *mut qjs::JSRuntime,
    call_vec: &mut Vec<ExecutingTimer>,
    sleep: Option<&mut Pin<&mut Sleep>>,
    deadline: Option<&mut Instant>,
) -> Result<bool> {
    lexe_utils::driver_poll::poll_native_drivers(rt);

    static FAR_FUTURE: Duration = Duration::from_secs(84200 * 365 * 30);

    let mut rt_timers = RT_TIMER_STATE.lock().unwrap();
    if !rt_timers.iter().any(|state| state.rt == rt) {
        return Ok(false);
    }
    let state = get_timer_state(&mut rt_timers, rt);
    let now = Instant::now();

    let rt_key = event_loop::rt_key_from_ptr(rt as *mut std::ffi::c_void);
    if !should_keep_timer_loop(state, rt_key) {
        state.running = false;
        return Ok(false);
    }

    // Snapshot order, not callbacks. An earlier callback, a nextTick or a
    // promise may cancel or refresh another timer from this very batch.
    let mut had_items = !state.timers.is_empty();
    let mut lowest = now + FAR_FUTURE;
    let mut first_ctx = None;
    for (&id, timeout) in &state.timers {
        if timeout.deadline <= now {
            first_ctx.get_or_insert(timeout.raw_ctx);
            call_vec.push(ExecutingTimer {
                deadline: timeout.deadline,
                id,
                hook_id: timeout.hook_id,
            });
            if timeout.repeating {
                lowest = lowest.min(next_interval(timeout.deadline, now, timeout.interval));
            }
        } else {
            lowest = lowest.min(timeout.deadline);
        }
    }

    let std_now = std::time::Instant::now();
    let eld_next_delay = lexe_utils::perf::poll_eld_samplers(rt_key, std_now)
        .map(|dl| dl.saturating_duration_since(std_now));
    if let Some(rem) = eld_next_delay {
        had_items = true;
        let eld_dl = now + rem.max(Duration::from_millis(1));
        if eld_dl < lowest {
            lowest = eld_dl;
        }
    }

    if had_items {
        // JS delays are already normalized when scheduled. A second minimum
        // here would postpone short intervals and timers already nearly due.
        if let Some(sleep) = sleep {
            sleep.as_mut().reset(lowest);
        }
        if let Some(deadline) = deadline {
            *deadline = lowest;
        }
        state.deadline = lowest;
    }

    drop(rt_timers);

    call_vec.sort_unstable_by_key(|t| (t.deadline, t.id));
    if let Some(raw) = first_ctx {
        let ctx = unsafe { Ctx::from_raw(raw) };
        while ctx.execute_pending_job() {}
    }

    for ExecutingTimer {
        deadline,
        id,
        hook_id,
    } in call_vec.drain(..)
    {
        let (raw, callback, repeating, immediate) = {
            let mut timers = RT_TIMER_STATE.lock().unwrap();
            let state = get_timer_state(&mut timers, rt);
            let Some(timeout) = state.timers.get_mut(&id) else {
                continue;
            };
            if timeout.hook_id != hook_id || timeout.deadline != deadline {
                continue;
            }
            state.executing_hook_id = hook_id;
            if timeout.immediate {
                // An immediate has left the queue before its callback runs.
                let timeout = state.timers.remove(&id).unwrap();
                timeout.status.set(Status::Fired);
                timeout.loop_ref.unreference();
                (timeout.raw_ctx, timeout.callback, false, true)
            } else {
                // A Timeout remains active during the callback. Self-clear
                // and refresh see the same timer and can change its lifetime.
                if timeout.repeating {
                    timeout.deadline = next_interval(deadline, Instant::now(), timeout.interval);
                }
                (
                    timeout.raw_ctx,
                    timeout.callback.clone(),
                    timeout.repeating,
                    false,
                )
            }
        };
        let _guard = ExecutingGuard { rt };
        let ctx = unsafe { Ctx::from_raw(raw) };
        let callback = callback.restore(&ctx)?;
        lexe_utils::perf::add_events(rt_key, 1);
        invoke_async_hook(&ctx, HookType::Before, ProviderType::None, hook_id)?;
        let result = {
            let _span = lexe_utils::trace_events::environment(if immediate {
                "CheckImmediate"
            } else {
                "RunTimers"
            });
            callback.call::<_, ()>(()).catch(&ctx)
        };
        let mut completed = !repeating;
        if !repeating {
            let mut timers = RT_TIMER_STATE.lock().unwrap();
            let state = get_timer_state(&mut timers, rt);
            if let Some(timeout) = state.timers.get(&id) {
                if timeout.deadline == deadline && timeout.hook_id == hook_id {
                    let timeout = state.timers.remove(&id).unwrap();
                    timeout.status.set(Status::Fired);
                    timeout.loop_ref.unreference();
                    drop(timers);
                    drop(timeout);
                } else {
                    completed = false;
                }
            }
        }
        let interrupted = immediate && result.is_err();
        if let Err(err) = result {
            lexe_context::report_callback_error(&ctx, err);
        }
        invoke_async_hook(&ctx, HookType::After, ProviderType::None, hook_id)?;
        // After a recovered throw, resume the outstanding immediate queue
        // before draining ticks scheduled by the throwing callback.
        if !interrupted {
            while ctx.execute_pending_job() {}
        }
        lexe_utils::perf::flush_pending_gc(&ctx);
        let destroy = completed || {
            let mut timers = RT_TIMER_STATE.lock().unwrap();
            let state = get_timer_state(&mut timers, rt);
            !state.timers.contains_key(&id)
        };
        if destroy {
            destroy_timer_hook(&ctx, hook_id);
        }
    }

    // Whether the loop may exit must be decided from the state that exists
    // *after* every callback above has run. A callback - or the microtasks its
    // promise continuation drains - can register a new timer, so any snapshot
    // taken before this point describes a list that no longer exists. Deciding
    // from such a snapshot drops a freshly registered timer and stops the loop
    // with work still queued, which strands the process when the drain is
    // parked and cannot restart the loop.
    let mut rt_timers = RT_TIMER_STATE.lock().unwrap();
    let state = get_timer_state(&mut rt_timers, rt);

    let has_items = !state.timers.is_empty() || lexe_utils::perf::has_active_eld_samplers(rt_key);

    if !should_keep_timer_loop(state, rt_key) || !has_items {
        state.running = false;
        drop(rt_timers);
        return Ok(false);
    }

    state.running = true;
    drop(rt_timers);
    Ok(true)
}

/// Whether referenced timers or HTTP/ref state require the timer loop to stay up.
pub fn keeps_timers_alive(rt: *mut qjs::JSRuntime) -> bool {
    let rt_key = event_loop::rt_key_from_ptr(rt as *mut std::ffi::c_void);
    let Ok(guard) = RT_TIMER_STATE.lock() else {
        return false;
    };
    let Some(state) = guard.iter().find(|s| s.rt == rt) else {
        return false;
    };
    should_keep_timer_loop(state, rt_key)
}

/// Any scheduled timer callback (including unref) still pending execution.
pub fn has_pending_timer_callbacks(rt: *mut qjs::JSRuntime) -> bool {
    let Ok(guard) = RT_TIMER_STATE.lock() else {
        return false;
    };
    guard
        .iter()
        .find(|s| s.rt == rt)
        .is_some_and(|state| !state.timers.is_empty())
}

/// Drop every pending timer callback for this runtime before a natural exit.
///
/// Node does not run timers left over at shutdown, and holding their
/// `Persistent<Function>` values past runtime teardown trips QuickJS's
/// `list_empty(&rt->gc_obj_list)` assertion. Referenced callbacks normally keep
/// the loop alive, so reaching this point means we are exiting regardless.
pub fn discard_all_timers_on_process_exit<'js>(
    ctx: &Ctx<'js>,
    rt: *mut qjs::JSRuntime,
) -> Result<()> {
    let destroy_ids: Vec<usize> = {
        let mut rt_timers = RT_TIMER_STATE.lock().unwrap();
        let state = get_timer_state(&mut rt_timers, rt);
        let ids: Vec<_> = state
            .timers
            .drain()
            .map(|(_, timeout)| {
                timeout.loop_ref.unreference();
                timeout.hook_id
            })
            .collect();
        state.running = false;
        state.notify.notify_one();
        ids
    };

    if let Ok(Some(func)) = ctx.globals().get_optional::<_, Function>("invokeAsyncHook") {
        for hook_id in destroy_ids {
            if hook_id != 0 {
                let _ = func.call::<_, ()>(("destroy", "Timeout", hook_id));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use lexe_test::{call_test, test_async_with, ModuleEvaluator};

    use super::*;

    #[test]
    fn recurring_deadlines_keep_tick_boundaries_without_catching_up() {
        let due = Instant::now();
        let late = due + Duration::from_micros(800);
        assert_eq!(next_interval(due, late, 1), due + Duration::from_millis(1));
        let stalled = late + Duration::from_millis(15);
        assert_eq!(
            next_interval(due, stalled, 4),
            due + Duration::from_millis(19)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn polling_preserves_the_earliest_timer_deadline() {
        test_async_with(|ctx| {
            Box::pin(async move {
                init(&ctx).unwrap();
                let rt = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
                let start = Instant::now();
                let handle: Value = ctx.eval("setInterval(() => {}, 1)").unwrap();
                let mut deadline = start;
                let pending = poll_timers(rt, &mut Vec::new(), None, Some(&mut deadline)).unwrap();
                let clear: Function = ctx.globals().get("clearInterval").unwrap();
                clear.call::<_, ()>((handle,)).unwrap();
                assert!(pending);
                assert_eq!(deadline - start, Duration::from_millis(1));
            })
        })
        .await;
    }

    #[tokio::test]
    async fn test_timers() {
        test_async_with(|ctx| {
            Box::pin(async move {
                init(&ctx).unwrap();

                ModuleEvaluator::eval_rust::<TimersModule>(ctx.clone(), "timers")
                    .await
                    .unwrap();

                let module = ModuleEvaluator::eval_js(
                    ctx.clone(),
                    "test_setTimeout",
                    r#"
                        import { setTimeout } from 'timers';
                        export async function test() {
                            return new Promise((resolve) => {
                                setTimeout(() => resolve('timeout'), 100);
                            });
                        }
                    "#,
                )
                .await
                .unwrap();
                let result = call_test::<String, _>(&ctx, &module, ()).await;
                assert_eq!(result, "timeout");

                let module = ModuleEvaluator::eval_js(
                    ctx.clone(),
                    "test_setImmediate",
                    r#"
                        import { setImmediate } from 'timers';
                        export async function test() {
                            return new Promise((resolve) => {
                                setImmediate(() => resolve('immediate'));
                            });
                        }
                    "#,
                )
                .await
                .unwrap();
                let result = call_test::<String, _>(&ctx, &module, ()).await;
                assert_eq!(result, "immediate");

                let module = ModuleEvaluator::eval_js(
                    ctx.clone(),
                    "test_args",
                    r#"
                        import { setTimeout, setImmediate } from 'timers';
                        export async function test() {
                            const a = await new Promise((resolve) => {
                                setTimeout((x, y) => resolve(x + y), 10, 1, 2);
                            });
                            const b = await new Promise((resolve) => {
                                setImmediate((x) => resolve(x), 'ok');
                            });
                            return [a, b];
                        }
                    "#,
                )
                .await
                .unwrap();
                let result = call_test::<Vec<rquickjs::Value>, _>(&ctx, &module, ()).await;
                // Just ensure it completes without hang; detailed checks in JS unit tests.
                assert_eq!(result.len(), 2);

                let module = ModuleEvaluator::eval_js(
                    ctx.clone(),
                    "test_clearImmediate",
                    r#"
                        import { setImmediate, clearImmediate } from 'timers';
                        export async function test() {
                            return new Promise((resolve) => {
                                const id = setImmediate(() => resolve('should not'));
                                clearImmediate(id);
                                setImmediate(() => resolve('canceled'));
                            });
                        }
                    "#,
                )
                .await
                .unwrap();
                let result = call_test::<String, _>(&ctx, &module, ()).await;
                assert_eq!(result, "canceled");
            })
        })
        .await;
    }

    /// Regression: an interval cleared inside its own callback must wake the
    /// timer loop so the pending entry is dropped promptly (within a few ms),
    /// not after a full interval cycle. Without the wake, the loop sleeps
    /// until the next period and a CLI process cannot exit until then.
    ///
    /// The check inspects the internal timer list directly from Rust because
    /// any JS-side probe timer would itself notify the loop and mask the bug.
    #[tokio::test]
    async fn self_clearing_interval_wakes_loop_and_drops_entry() {
        test_async_with(|ctx| {
            Box::pin(async move {
                init(&ctx).unwrap();
                ModuleEvaluator::eval_rust::<TimersModule>(ctx.clone(), "timers")
                    .await
                    .unwrap();

                let rt_ptr = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };

                // Schedule a self-clearing interval. The JS fn resolves the
                // promise from inside the callback, so once `call_test`
                // returns we know the clear already happened. No other timer
                // is scheduled, so nothing masks a missing loop wake-up.
                let module = ModuleEvaluator::eval_js(
                    ctx.clone(),
                    "test_self_clear_wake",
                    r#"
                        export function test() {
                            return new Promise((resolve) => {
                                const handle = setInterval(() => {
                                    clearInterval(handle);
                                    resolve();
                                }, 300);
                            });
                        }
                    "#,
                )
                .await
                .unwrap();
                call_test::<(), _>(&ctx, &module, ()).await;

                // With the fix the loop is woken during the await above and the
                // pending entry is already gone. Poll for a window well short
                // of the next 300ms cycle to also cover slow CI scheduling.
                let mut removed = false;
                for _ in 0..15 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    let empty = {
                        let rt_timers = RT_TIMER_STATE.lock().unwrap();
                        rt_timers
                            .iter()
                            .find(|s| s.rt == rt_ptr)
                            .map(|s| s.timers.is_empty())
                            .unwrap_or(true)
                    };
                    if empty {
                        removed = true;
                        break;
                    }
                }
                assert!(
                    removed,
                    "timer loop was not woken after interval self-clear; \
                     pending entry lingered for a full cycle"
                );
            })
        })
        .await;
    }
}
