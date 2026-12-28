// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{cell::RefCell, collections::HashMap, marker::PhantomData};

use lexe_hooking::{register_finalization_registry, set_async_tracking_active, AsyncTrackingState};
use lexe_utils::{
    module::{export_default, ModuleInfo},
    result::ResultExt,
};
use rquickjs::{
    module::{Declarations, Exports, ModuleDef},
    prelude::Func,
    promise::PromiseHookType,
    qjs,
    runtime::PromiseHook,
    Ctx, Exception, Function, JsLifetime, Object, Result, Value,
};

mod finalization_registry;

use crate::finalization_registry::init_finalization_registry;

type AsyncId = u64;
type TriggerAsyncId = i64;

const BOOTSTRAP_CONTEXT: (AsyncId, TriggerAsyncId) = (1, 0);

/// User-facing hooks from `createHook()`. Dispatched whenever at least one
/// hook has been enabled via `.enable()`.
#[derive(Clone)]
struct Hook<'js> {
    owner: Object<'js>,
    init: Option<Function<'js>>,
    before: Option<Function<'js>>,
    after: Option<Function<'js>>,
    promise_resolve: Option<Function<'js>>,
    destroy: Option<Function<'js>>,
}

/// Internal hooks for AsyncLocalStorage (and other runtime consumers).
/// Always dispatched when tracking is active.
struct InternalHook<'js> {
    init: Option<Function<'js>>,
    before: Option<Function<'js>>,
    after: Option<Function<'js>>,
    destroy: Option<Function<'js>>,
}

struct AsyncHookState<'js> {
    hooks: Vec<Hook<'js>>,
    internal_hooks: Vec<InternalHook<'js>>,
    context_frames: bool,
    frame_constructor: Option<Function<'js>>,
    /// Number of enabled AsyncLocalStorage (or other internal) consumers.
    internal_consumer_count: usize,
    // Changes during a hook take effect after the outermost dispatch, including
    // any async resources created recursively by the hook itself.
    dispatch_depth: usize,
    pending_hooks: Option<Vec<Hook<'js>>>,
    pending_destroy: Vec<AsyncId>,
}

impl Default for AsyncHookState<'_> {
    fn default() -> Self {
        Self::new()
    }
}

impl AsyncHookState<'_> {
    fn new() -> Self {
        Self {
            hooks: Vec::new(),
            internal_hooks: Vec::new(),
            context_frames: true,
            frame_constructor: None,
            internal_consumer_count: 0,
            dispatch_depth: 0,
            pending_hooks: None,
            pending_destroy: Vec::new(),
        }
    }
}

unsafe impl<'js> JsLifetime<'js> for AsyncHookState<'js> {
    type Changed<'to> = AsyncHookState<'to>;
}

use lexe_utils::trace_events::{self as events, json};
const ASYNC_GROUP: &str = "node,node.async_hooks";

struct AsyncHookIds<'js> {
    next_async_id: AsyncId,
    id_map: HashMap<usize, (AsyncId, TriggerAsyncId)>,
    current_id: (AsyncId, TriggerAsyncId),
    temporary_promises: Vec<(usize, AsyncId)>,
    scope_stack: Vec<(AsyncId, TriggerAsyncId, Option<Object<'js>>)>,
    current_resource: Option<Object<'js>>,
    bootstrap_resource: Option<Object<'js>>,
    fallback_resources: HashMap<AsyncId, Object<'js>>,
    trace_names: HashMap<AsyncId, String>,
    _marker: PhantomData<&'js ()>,
}

impl Default for AsyncHookIds<'_> {
    fn default() -> Self {
        Self::new()
    }
}

impl AsyncHookIds<'_> {
    fn new() -> Self {
        Self {
            next_async_id: 1,
            id_map: HashMap::new(),
            current_id: BOOTSTRAP_CONTEXT,
            temporary_promises: Vec::new(),
            scope_stack: Vec::new(),
            current_resource: None,
            bootstrap_resource: None,
            fallback_resources: HashMap::new(),
            trace_names: HashMap::new(),
            _marker: PhantomData,
        }
    }
}

unsafe impl<'js> JsLifetime<'js> for AsyncHookIds<'js> {
    type Changed<'to> = AsyncHookIds<'to>;
}

/// Shared ID allocator for promises, timers, DNS, and AsyncResource.
/// Skips 0 and the bootstrap ID 1.
fn allocate_async_id(ids: &mut AsyncHookIds<'_>) -> AsyncId {
    loop {
        ids.next_async_id = ids.next_async_id.wrapping_add(1);
        let id = ids.next_async_id;
        if id > 1 {
            return id;
        }
    }
}

/// Tracking is active when internal consumers or enabled `createHook()`
/// instances exist. When both counts are zero, promise/async Init fast-paths
/// skip tracking completely.
fn should_track(state: &AsyncHookState<'_>) -> bool {
    state.internal_consumer_count > 0 || !state.hooks.is_empty()
}

fn refresh_tracking_flag(ctx: &Ctx<'_>) -> Result<()> {
    let active = {
        let bind_state = ctx.userdata::<RefCell<AsyncHookState>>().or_throw(ctx)?;
        let state = bind_state.borrow();
        should_track(&state)
    };
    set_async_tracking_active(ctx, active);
    Ok(())
}

fn create_hook<'js>(ctx: &Ctx<'js>) -> Result<Function<'js>> {
    let factory: Function = ctx.eval(
        r#"(function(toggle) {
        class AsyncHook {
            #callbacks = Object.create(null);
            constructor({ init, before, after, destroy, promiseResolve }) {
                const callbacks = { init, before, after, destroy, promiseResolve };
                for (const name of Object.keys(callbacks)) {
                    const fn = callbacks[name];
                    if (fn === undefined) continue;
                    if (typeof fn !== "function") {
                        const err = new TypeError("hook." + name + " must be a function");
                        err.code = "ERR_ASYNC_CALLBACK";
                        throw err;
                    }
                    this.#callbacks[name] = Function.prototype.bind.call(fn, this);
                }
            }
            enable() { toggle(this, this.#callbacks); return this; }
            disable() { toggle(this, null); return this; }
        }
        return function createHook(callbacks) { return new AsyncHook(callbacks); };
    })"#,
    )?;
    factory.call((Func::from(toggle_hook),))
}

fn toggle_hook<'js>(
    ctx: Ctx<'js>,
    owner: Object<'js>,
    callbacks: Option<Object<'js>>,
) -> Result<()> {
    {
        let binding = ctx.userdata::<RefCell<AsyncHookState>>().or_throw(&ctx)?;
        let mut state = binding.borrow_mut();
        let hooks = if state.dispatch_depth == 0 {
            &mut state.hooks
        } else {
            let AsyncHookState {
                hooks,
                pending_hooks,
                ..
            } = &mut *state;
            pending_hooks.get_or_insert_with(|| hooks.clone())
        };
        let position = hooks.iter().position(|hook| hook.owner == owner);
        match (position, callbacks) {
            (None, Some(callbacks)) => hooks.push(Hook {
                owner,
                init: callbacks.get("init")?,
                before: callbacks.get("before")?,
                after: callbacks.get("after")?,
                promise_resolve: callbacks.get("promiseResolve")?,
                destroy: callbacks.get("destroy")?,
            }),
            (Some(index), None) => {
                hooks.remove(index);
            },
            _ => return Ok(()),
        }
        if state.dispatch_depth > 0 {
            return Ok(());
        }
    }
    refresh_tracking_flag(&ctx)
}

fn dispatch_user<'js, A: rquickjs::function::IntoArgs<'js>>(
    ctx: &Ctx<'js>,
    callbacks: Vec<Function<'js>>,
    args: impl Fn() -> A,
) -> Result<()> {
    if callbacks.is_empty() {
        return Ok(());
    }
    // Drop the userdata guard before invoking JS. A hook may require a
    // builtin for the first time and install its per-context constructors.
    ctx.userdata::<RefCell<AsyncHookState>>()
        .or_throw(ctx)?
        .borrow_mut()
        .dispatch_depth += 1;
    let result = callbacks
        .into_iter()
        .try_for_each(|func| func.call::<_, ()>(args()));
    let binding = ctx.userdata::<RefCell<AsyncHookState>>().or_throw(ctx)?;
    let mut state = binding.borrow_mut();
    state.dispatch_depth -= 1;
    if state.dispatch_depth == 0 {
        if let Some(hooks) = state.pending_hooks.take() {
            state.hooks = hooks;
            set_async_tracking_active(ctx, should_track(&state));
        }
    }
    drop(state);
    if let Err(rquickjs::Error::Exception) = result {
        // Async hook failures are fatal, even with an uncaughtException handler.
        let error = ctx.catch();
        let key = rquickjs::Symbol::new_global(ctx.clone(), "lexe.process")?;
        if let Some(proc) = ctx.globals().get::<_, Option<Object>>(key)? {
            let key = rquickjs::Symbol::new_global(ctx.clone(), "lexe.fatalAsyncHook")?;
            if let Some(fatal) = proc.get::<_, Option<Function>>(key)? {
                return fatal.call((error,));
            }
        }
        return Err(ctx.throw(error));
    }
    result
}

/// Register an internal hook used by AsyncLocalStorage.
fn register_internal_hook<'js>(ctx: Ctx<'js>, hooks_obj: Object<'js>) -> Result<()> {
    let hook = InternalHook {
        init: hooks_obj.get::<_, Function>("init").ok(),
        before: hooks_obj.get::<_, Function>("before").ok(),
        after: hooks_obj.get::<_, Function>("after").ok(),
        destroy: hooks_obj.get::<_, Function>("destroy").ok(),
    };
    {
        let binding = ctx.userdata::<RefCell<AsyncHookState>>().or_throw(&ctx)?;
        let mut state = binding.borrow_mut();
        state.internal_hooks.push(hook);
    }
    Ok(())
}

/// Adjust internal consumer count (AsyncLocalStorage enable/disable).
fn set_internal_consumer_count(ctx: Ctx<'_>, count: usize) -> Result<()> {
    {
        let binding = ctx.userdata::<RefCell<AsyncHookState>>().or_throw(&ctx)?;
        let mut state = binding.borrow_mut();
        state.internal_consumer_count = count;
    }
    refresh_tracking_flag(&ctx)?;
    Ok(())
}

fn current_id(ctx: Ctx<'_>) -> Result<u64> {
    execution_async_id(ctx)
}

fn execution_async_id(ctx: Ctx<'_>) -> Result<u64> {
    let bind_ids = ctx.userdata::<RefCell<AsyncHookIds>>().or_throw(&ctx)?;
    let ids = bind_ids.borrow();
    Ok(ids.current_id.0)
}

fn execution_async_resource<'js>(ctx: Ctx<'js>) -> Result<Object<'js>> {
    let bind_ids = ctx
        .userdata::<RefCell<AsyncHookIds<'js>>>()
        .or_throw(&ctx)?;
    let mut ids = bind_ids.borrow_mut();
    if let Some(res) = ids.current_resource.as_ref() {
        return Ok(res.clone());
    }
    let async_id = ids.current_id.0;
    if async_id <= 1 {
        if let Some(res) = ids.bootstrap_resource.as_ref() {
            return Ok(res.clone());
        }
        let res = Object::new(ctx.clone())?;
        ids.bootstrap_resource = Some(res.clone());
        return Ok(res);
    }
    if let Some(res) = ids.fallback_resources.get(&async_id) {
        return Ok(res.clone());
    }
    let res = Object::new(ctx.clone())?;
    ids.fallback_resources.insert(async_id, res.clone());
    Ok(res)
}

fn trigger_async_id(ctx: Ctx<'_>) -> Result<i64> {
    let bind_ids = ctx.userdata::<RefCell<AsyncHookIds>>().or_throw(&ctx)?;
    let ids = bind_ids.borrow();
    Ok(ids.current_id.1)
}

#[derive(Clone, Copy)]
enum HookKind {
    Init,
    Before,
    After,
    PromiseResolve,
    Destroy,
}

/// Collect enabled user hook callbacks of one kind.
fn collect_enabled_user_hooks<'js>(
    state: &AsyncHookState<'js>,
    kind: HookKind,
) -> Vec<Function<'js>> {
    let mut funcs = Vec::new();
    for hook in &state.hooks {
        let func = match kind {
            HookKind::Init => hook.init.as_ref(),
            HookKind::Before => hook.before.as_ref(),
            HookKind::After => hook.after.as_ref(),
            HookKind::PromiseResolve => hook.promise_resolve.as_ref(),
            HookKind::Destroy => hook.destroy.as_ref(),
        };
        if let Some(func) = func {
            funcs.push(func.clone());
        }
    }
    funcs
}

fn collect_internal_hooks<'js>(state: &AsyncHookState<'js>, kind: HookKind) -> Vec<Function<'js>> {
    let mut funcs = Vec::new();
    for hook in &state.internal_hooks {
        let func = match kind {
            HookKind::Init => hook.init.as_ref(),
            HookKind::Before => hook.before.as_ref(),
            HookKind::After => hook.after.as_ref(),
            HookKind::PromiseResolve => None,
            HookKind::Destroy => hook.destroy.as_ref(),
        };
        if let Some(func) = func {
            funcs.push(func.clone());
        }
    }
    funcs
}

fn has_enabled_destroy_hooks(ctx: &Ctx<'_>) -> Result<bool> {
    let bind_state = ctx.userdata::<RefCell<AsyncHookState>>().or_throw(ctx)?;
    let state = bind_state.borrow();
    if state.internal_consumer_count > 0 && state.internal_hooks.iter().any(|h| h.destroy.is_some())
    {
        return Ok(true);
    }
    Ok(state.hooks.iter().any(|hook| hook.destroy.is_some()))
}

fn has_enabled_init_hooks(ctx: &Ctx<'_>) -> Result<bool> {
    let bind_state = ctx.userdata::<RefCell<AsyncHookState>>().or_throw(ctx)?;
    let state = bind_state.borrow();
    if state.internal_consumer_count > 0 && state.internal_hooks.iter().any(|h| h.init.is_some()) {
        return Ok(true);
    }
    Ok(state.hooks.iter().any(|hook| hook.init.is_some()))
}

fn push_async_context<'js>(
    ctx: &Ctx<'js>,
    id: (AsyncId, TriggerAsyncId),
    resource: Option<Object<'js>>,
) -> Result<()> {
    let bind_ids = ctx.userdata::<RefCell<AsyncHookIds<'js>>>().or_throw(ctx)?;
    let mut ids = bind_ids.borrow_mut();
    let prev_id = ids.current_id;
    let prev_res = ids.current_resource.take();
    ids.scope_stack.push((prev_id.0, prev_id.1, prev_res));
    ids.current_id = id;
    ids.current_resource = resource;
    Ok(())
}

fn pop_async_context<'js>(ctx: &Ctx<'js>) -> Result<()> {
    let bind_ids = ctx.userdata::<RefCell<AsyncHookIds<'js>>>().or_throw(ctx)?;
    let mut ids = bind_ids.borrow_mut();
    if let Some((pid, ptid, pres)) = ids.scope_stack.pop() {
        ids.current_id = (pid, ptid);
        ids.current_resource = pres;
    } else {
        ids.current_id = BOOTSTRAP_CONTEXT;
        ids.current_resource = None;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// AsyncResource native bridges (not exported on globalThis)
// ---------------------------------------------------------------------------

fn async_resource_allocate(ctx: Ctx<'_>) -> Result<Object<'_>> {
    let async_id = {
        let bind_ids = ctx.userdata::<RefCell<AsyncHookIds>>().or_throw(&ctx)?;
        let mut ids = bind_ids.borrow_mut();
        allocate_async_id(&mut ids)
    };

    let out = Object::new(ctx.clone())?;
    out.set("asyncId", async_id)?;
    Ok(out)
}

fn async_resource_emit_init<'js>(
    ctx: Ctx<'js>,
    resource: Object<'js>,
    type_name: String,
    async_id: u64,
    trigger_async_id: i64,
) -> Result<bool> {
    let tracking = {
        let bind_state = ctx.userdata::<RefCell<AsyncHookState>>().or_throw(&ctx)?;
        let track = should_track(&bind_state.borrow());
        track
    };
    let tracing = events::enabled(ASYNC_GROUP);
    if tracing {
        let handle = ctx.userdata::<RefCell<AsyncHookIds>>().or_throw(&ctx)?;
        let mut ids = handle.borrow_mut();
        let execution = ids.current_id.0;
        events::emit(ASYNC_GROUP, &type_name, 'b', Some(async_id), || {
            json!({
                "data": {"executionAsyncId":execution,"triggerAsyncId":trigger_async_id}
            })
        });
        ids.trace_names.insert(async_id, type_name.clone());
    }
    if !tracking {
        return Ok(tracing);
    }

    if type_name.is_empty() && has_enabled_init_hooks(&ctx)? {
        return Err(lexe_utils::error::with_code(
            &ctx,
            Exception::throw_type(&ctx, "Invalid name for async \"type\": "),
            "ERR_ASYNC_TYPE",
        ));
    }

    let (internal_fns, user_fns) = {
        let bind_state = ctx.userdata::<RefCell<AsyncHookState>>().or_throw(&ctx)?;
        let state = bind_state.borrow();
        let internal = collect_internal_hooks(&state, HookKind::Init);
        let user = if !state.hooks.is_empty() {
            collect_enabled_user_hooks(&state, HookKind::Init)
        } else {
            Vec::new()
        };
        (internal, user)
    };

    let resource_val: Value = resource.into_value();
    for func in internal_fns {
        let _ = func.call::<_, ()>((
            async_id,
            type_name.as_str(),
            trigger_async_id,
            resource_val.clone(),
        ));
    }
    dispatch_user(&ctx, user_fns, || {
        (
            async_id,
            type_name.as_str(),
            trigger_async_id,
            resource_val.clone(),
        )
    })?;

    has_enabled_destroy_hooks(&ctx)
}

fn trace_callback(ctx: &Ctx<'_>, id: AsyncId, phase: char) {
    if !events::enabled(ASYNC_GROUP) {
        return;
    }
    if let Some(handle) = ctx.userdata::<RefCell<AsyncHookIds>>() {
        if let Some(name) = handle.borrow().trace_names.get(&id) {
            events::emit(
                ASYNC_GROUP,
                &format!("{name}_CALLBACK"),
                phase,
                Some(id),
                || json!({}),
            );
        }
    }
}

fn async_resource_before<'js>(
    ctx: Ctx<'js>,
    async_id: u64,
    trigger_async_id: i64,
    resource: Option<Object<'js>>,
) -> Result<()> {
    push_async_context(&ctx, (async_id, trigger_async_id), resource)?;
    trace_callback(&ctx, async_id, 'b');

    let (internal_fns, user_fns) = {
        let bind_state = ctx.userdata::<RefCell<AsyncHookState>>().or_throw(&ctx)?;
        let state = bind_state.borrow();
        let internal = collect_internal_hooks(&state, HookKind::Before);
        let user = if !state.hooks.is_empty() {
            collect_enabled_user_hooks(&state, HookKind::Before)
        } else {
            Vec::new()
        };
        (internal, user)
    };
    for func in internal_fns {
        let _ = func.call::<_, ()>((async_id,));
    }
    dispatch_user(&ctx, user_fns, || (async_id,))?;
    Ok(())
}

fn async_resource_after(ctx: Ctx<'_>, async_id: u64) -> Result<()> {
    trace_callback(&ctx, async_id, 'e');
    let (internal_fns, user_fns) = {
        let bind_state = ctx.userdata::<RefCell<AsyncHookState>>().or_throw(&ctx)?;
        let state = bind_state.borrow();
        let internal = collect_internal_hooks(&state, HookKind::After);
        let user = if !state.hooks.is_empty() {
            collect_enabled_user_hooks(&state, HookKind::After)
        } else {
            Vec::new()
        };
        (internal, user)
    };
    for func in internal_fns {
        let _ = func.call::<_, ()>((async_id,));
    }
    dispatch_user(&ctx, user_fns, || (async_id,))?;

    pop_async_context(&ctx)?;
    Ok(())
}

/// The identity of a native async operation. Only enter it for synchronous
/// callbacks: keeping a scope across an await leaks context into other requests.
#[derive(Clone, Copy)]
pub struct NativeAsyncResource {
    async_id: AsyncId,
    trigger_async_id: TriggerAsyncId,
    needs_destroy: bool,
}

pub struct NativeAsyncScope<'js> {
    ctx: Ctx<'js>,
    resource: NativeAsyncResource,
    destroy_on_drop: bool,
}

impl NativeAsyncResource {
    pub fn new<'js>(ctx: &Ctx<'js>, object: Object<'js>, kind: &str) -> Result<Self> {
        Self::with_trigger(ctx, object, kind, None)
    }

    fn with_trigger<'js>(
        ctx: &Ctx<'js>,
        object: Object<'js>,
        kind: &str,
        parent: Option<AsyncId>,
    ) -> Result<Self> {
        if ctx.userdata::<RefCell<AsyncHookIds>>().is_none() {
            return Ok(Self {
                async_id: 0,
                trigger_async_id: 0,
                needs_destroy: false,
            });
        }
        let (async_id, trigger_async_id) = {
            let bind_ids = ctx.userdata::<RefCell<AsyncHookIds>>().or_throw(ctx)?;
            let mut ids = bind_ids.borrow_mut();
            let trigger = parent.unwrap_or(ids.current_id.0) as TriggerAsyncId;
            (allocate_async_id(&mut ids), trigger)
        };
        let needs_destroy =
            async_resource_emit_init(ctx.clone(), object, kind.into(), async_id, trigger_async_id)?;
        Ok(Self {
            async_id,
            trigger_async_id,
            needs_destroy,
        })
    }

    pub fn enter<'js>(self, ctx: &Ctx<'js>, object: Object<'js>) -> Result<NativeAsyncScope<'js>> {
        if self.async_id != 0 {
            async_resource_before(
                ctx.clone(),
                self.async_id,
                self.trigger_async_id,
                Some(object),
            )?;
        }
        Ok(NativeAsyncScope {
            ctx: ctx.clone(),
            resource: self,
            destroy_on_drop: false,
        })
    }

    pub fn destroy(self, ctx: &Ctx<'_>) {
        if self.needs_destroy {
            let _ = async_resource_destroy(ctx.clone(), self.async_id);
        }
    }
}

/// A native request owns its JS handle until completion. Keeping a request
/// across an await is safe. Enter only for synchronous completion work.
pub struct NativeRequest<'js>(Option<(NativeAsyncResource, Object<'js>)>);

impl<'js> NativeRequest<'js> {
    pub fn new(ctx: &Ctx<'js>, provider: &str) -> Result<Self> {
        if ctx.userdata::<RefCell<AsyncHookIds>>().is_none() {
            return Ok(Self(None));
        }
        Self::with_handle(ctx, provider, Object::new(ctx.clone())?)
    }

    pub fn with_handle(ctx: &Ctx<'js>, provider: &str, handle: Object<'js>) -> Result<Self> {
        if ctx.userdata::<RefCell<AsyncHookIds>>().is_none() {
            return Ok(Self(None));
        }
        let resource = NativeAsyncResource::new(ctx, handle.clone(), provider)?;
        Ok(Self(Some((resource, handle))))
    }

    pub fn identity(&self) -> Option<NativeAsyncResource> {
        self.0.as_ref().map(|(resource, _)| *resource)
    }

    pub fn with_trigger(ctx: &Ctx<'js>, provider: &str, parent: Option<AsyncId>) -> Result<Self> {
        let object = Object::new(ctx.clone())?;
        let resource = NativeAsyncResource::with_trigger(ctx, object.clone(), provider, parent)?;
        Ok(Self(Some((resource, object))))
    }

    pub fn child(&self, provider: &str) -> Result<Self> {
        let Some((resource, handle)) = &self.0 else {
            return Ok(Self(None));
        };
        let ctx = handle.ctx();
        let object = Object::new(ctx.clone())?;
        let child = NativeAsyncResource::with_trigger(
            ctx,
            object.clone(),
            provider,
            Some(resource.async_id),
        )?;
        Ok(Self(Some((child, object))))
    }

    pub fn enter(&self) -> Result<Option<NativeAsyncScope<'js>>> {
        self.0
            .as_ref()
            .map(|(resource, handle)| resource.enter(handle.ctx(), handle.clone()))
            .transpose()
    }

    /// Start the next request in the completion callback of the current one.
    pub fn advance(&mut self, provider: &str) -> Result<()> {
        if let Some((_, handle)) = &self.0 {
            let next = {
                let _scope = self.enter()?;
                Self::new(handle.ctx(), provider)?
            };
            *self = next;
        }
        Ok(())
    }
}

impl Drop for NativeRequest<'_> {
    fn drop(&mut self) {
        if let Some((resource, handle)) = self.0.take() {
            resource.destroy(handle.ctx());
        }
    }
}

pub fn begin_http_incoming_message_scope<'js>(
    ctx: Ctx<'js>,
    incoming: Object<'js>,
) -> Result<NativeAsyncScope<'js>> {
    let resource = NativeAsyncResource::new(&ctx, incoming.clone(), "HTTPINCOMINGMESSAGE")?;
    let mut guard = resource.enter(&ctx, incoming)?;
    guard.destroy_on_drop = true;
    Ok(guard)
}

impl Drop for NativeAsyncScope<'_> {
    fn drop(&mut self) {
        if self.resource.async_id != 0 {
            let _ = async_resource_after(self.ctx.clone(), self.resource.async_id);
        }
        if self.destroy_on_drop {
            self.resource.destroy(&self.ctx);
        }
    }
}

fn async_resource_destroy(ctx: Ctx<'_>, async_id: u64) -> Result<()> {
    dispatch_destroy_hooks(&ctx, async_id)
}

const ASYNC_RESOURCE_FACTORY_JS: &str = r#"(function (
  allocateNative,
  emitInitNative,
  beforeNative,
  afterNative,
  destroyNative,
  executionAsyncId,
  { invalidType }
) {
  const kAsyncId = Symbol("async_id_symbol");
  const kTriggerAsyncId = Symbol("trigger_async_id_symbol");
  const kDestroyed = Symbol("destroyed");

  const destroyRegistry = new FinalizationRegistry((held) => {
    if (held && !held.destroyed) {
      held.destroyed = true;
      destroyNative(held.asyncId);
    }
  });

  function validateType(type) {
    if (typeof type !== "string") throw invalidType("type", "of type string", type);
  }

  function validateFunction(fn, name) {
    if (typeof fn !== "function") throw invalidType(name, "of type function", fn);
  }

  function validateTriggerAsyncId(triggerAsyncId) {
    if (!Number.isSafeInteger(triggerAsyncId) || triggerAsyncId < -1) {
      throw Object.assign(new RangeError("Invalid triggerAsyncId value: " + String(triggerAsyncId)),
                          { code: "ERR_INVALID_ASYNC_ID" });
    }
  }

  class AsyncResource {
    constructor(type, options) {
      validateType(type);

      if (options === undefined) {
        options = {};
      }

      let triggerAsyncId;
      let requireManualDestroy = false;

      if (typeof options === "number") {
        triggerAsyncId = options;
      } else {
        if (options === null || typeof options !== "object") {
          throw new TypeError(
            'The "options" argument must be of type object. Received type ' + typeof options
          );
        }
        triggerAsyncId =
          options.triggerAsyncId === undefined
            ? executionAsyncId()
            : options.triggerAsyncId;
        requireManualDestroy = Boolean(options.requireManualDestroy);
      }

      validateTriggerAsyncId(triggerAsyncId);

      const state = allocateNative();
      this[kAsyncId] = state.asyncId;
      this[kTriggerAsyncId] = triggerAsyncId;
      const registerDestroy = emitInitNative(
        this,
        type,
        state.asyncId,
        triggerAsyncId
      );

      if (!requireManualDestroy && registerDestroy) {
        const destroyed = { destroyed: false, asyncId: state.asyncId };
        this[kDestroyed] = destroyed;
        destroyRegistry.register(this, destroyed);
      }
    }

    runInAsyncScope(fn, thisArg, ...args) {
      validateFunction(fn, "fn");

      beforeNative(this[kAsyncId], this[kTriggerAsyncId], this);

      try {
        // Avoid a native apply frame on the common zero-argument path.
        if (thisArg === undefined && args.length === 0) return fn();
        return Reflect.apply(fn, thisArg, args);
      } finally {
        afterNative(this[kAsyncId]);
      }
    }

    asyncId() {
      return this[kAsyncId];
    }

    triggerAsyncId() {
      return this[kTriggerAsyncId];
    }

    emitDestroy() {
      const destroyed = this[kDestroyed];
      if (destroyed !== undefined) {
        destroyed.destroyed = true;
      }
      destroyNative(this[kAsyncId]);
      return this;
    }

    bind(fn, thisArg) {
      validateFunction(fn, "fn");

      const resource = this;
      const dynamicThis = thisArg === undefined;

      const bound = function (...args) {
        return resource.runInAsyncScope(
          fn,
          dynamicThis ? this : thisArg,
          ...args
        );
      };

      let exposedResource = resource;

      Object.defineProperties(bound, {
        length: {
          configurable: true,
          enumerable: false,
          writable: false,
          value: fn.length,
        },
        asyncResource: {
          configurable: true,
          enumerable: true,
          get() {
            return exposedResource;
          },
          set(value) {
            exposedResource = value;
          },
        },
      });

      return bound;
    }

    static bind(fn, type, thisArg) {
      validateFunction(fn, "fn");
      type ||= fn.name;
      return new AsyncResource(type || "bound-anonymous-fn").bind(fn, thisArg);
    }
  }

  return AsyncResource;
})"#;

// Map-by-asyncId ALS. Requires Promise BEFORE/AFTER hooks (provided by the
// vendored QuickJS patch in vendor/rquickjs-sys) so await continuations switch
// executionAsyncId. Timer/DNS paths use the same id map via invokeAsyncHook.
const ASYNC_LOCAL_STORAGE_FACTORY_JS: &str = r#"(function (
  executionAsyncId,
  registerInternalHook,
  setInternalConsumerCount,
  invalidType
) {
  const activeSet = new Set();
  let hookRegistered = false;

  function ensureInternalHook() {
    if (hookRegistered) return;
    hookRegistered = true;
    registerInternalHook({
      init(asyncId, type, triggerAsyncId) {
        for (const als of activeSet) {
          if (!als.enabled) continue;
          let scope = als.storeMap.get(executionAsyncId());
          if (
            (!scope || !scope.active) &&
            triggerAsyncId > 1 &&
            (type === "Timeout" ||
              type === "Immediate" ||
              type === "TickObject" ||
              type === "Microtask" ||
              type === "HTTPINCOMINGMESSAGE")
          ) {
            scope = als.storeMap.get(triggerAsyncId);
          }
          if (scope && scope.active) {
            als.storeMap.set(asyncId, scope);
          }
        }
      },
      destroy(asyncId) {
        for (const als of activeSet) {
          als.storeMap.delete(asyncId);
        }
      },
    });
  }

  function refreshConsumerCount() {
    setInternalConsumerCount(activeSet.size);
  }

  function validateFunction(fn, name) {
    if (typeof fn !== "function") {
      const error = new TypeError(
        'The "' + name + '" argument must be of type function. Received type ' + typeof fn
      );
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
  }

  function readStore(als) {
    const scope = als.storeMap.get(executionAsyncId());
    if (scope && scope.active) return scope.store;
    return als._defaultValue;
  }

  function writeScope(als, store) {
    const scope = { store: store, active: true };
    als.storeMap.set(executionAsyncId(), scope);
    return scope;
  }

  class AsyncLocalStorage {
    constructor(options) {
      if (options !== undefined && (options === null || typeof options !== "object" || Array.isArray(options))) {
        throw invalidType("options", "of type object", options);
      }
      this.enabled = false;
      this._defaultValue = options !== undefined ? options.defaultValue : undefined;
      this._name =
        options !== undefined && options.name !== undefined ? `${options.name}` : "";
      // Register the callback boundary now. Do not retain this instance
      // or begin propagating stores until run() or enterWith().
      ensureInternalHook();
      // asyncId -> { store, active }
      this.storeMap = new Map();
    }

    get name() {
      return this._name;
    }

    _enable() {
      if (!this.enabled) {
        this.enabled = true;
        activeSet.add(this);
        refreshConsumerCount();
      }
    }

    disable() {
      if (this.enabled) {
        this.enabled = false;
        activeSet.delete(this);
        this.storeMap.clear();
        refreshConsumerCount();
      }
    }

    enterWith(store) {
      this._enable();
      writeScope(this, store);
    }

    getStore() {
      return readStore(this);
    }

    run(store, callback, ...args) {
      validateFunction(callback, "callback");
      this._enable();
      const id = executionAsyncId();
      const had = this.storeMap.has(id);
      const previous = this.storeMap.get(id);
      const scope = { store: store, active: true };
      this.storeMap.set(id, scope);
      try {
        return Reflect.apply(callback, null, args);
      } finally {
        if (had) {
          this.storeMap.set(id, previous);
        } else {
          this.storeMap.delete(id);
        }
      }
    }

    exit(callback, ...args) {
      validateFunction(callback, "callback");
      if (!this.enabled && this._defaultValue === undefined) {
        return Reflect.apply(callback, null, args);
      }
      const id = executionAsyncId();
      const had = this.storeMap.has(id);
      const previous = this.storeMap.get(id);
      this.storeMap.set(id, { store: undefined, active: true });
      try {
        return Reflect.apply(callback, null, args);
      } finally {
        if (had) {
          this.storeMap.set(id, previous);
        } else {
          this.storeMap.delete(id);
        }
      }
    }

    // Node 22/24: only static AsyncLocalStorage.bind(fn). No instance bind.

    static bind(fn) {
      validateFunction(fn, "fn");
      const snapshot = AsyncLocalStorage.snapshot();
      return function (...args) {
        const self = this;
        return snapshot(function () {
          return Reflect.apply(fn, self, args);
        });
      };
    }

    static snapshot() {
      const captures = [];
      for (const als of activeSet) {
        const id = executionAsyncId();
        const scope = als.storeMap.get(id);
        captures.push({
          als: als,
          had: !!(scope && scope.active),
          value: scope && scope.active ? scope.store : undefined,
        });
      }
      return function (callback, ...args) {
        validateFunction(callback, "callback");
        const restores = [];
        for (const cap of captures) {
          const id = executionAsyncId();
          const cur = cap.als.storeMap.get(id);
          restores.push({
            als: cap.als,
            had: !!(cur && cur.active),
            value: cur && cur.active ? cur.store : undefined,
            raw: cur,
          });
          if (cap.had) {
            cap.als.storeMap.set(id, { store: cap.value, active: true });
          } else {
            cap.als.storeMap.delete(id);
          }
        }
        for (const als of activeSet) {
          if (!captures.some(function (c) { return c.als === als; })) {
            const id = executionAsyncId();
            const cur = als.storeMap.get(id);
            restores.push({
              als: als,
              had: !!(cur && cur.active),
              value: cur && cur.active ? cur.store : undefined,
              raw: cur,
            });
            als.storeMap.delete(id);
          }
        }
        try {
          return Reflect.apply(callback, null, args);
        } finally {
          for (const r of restores) {
            const id = executionAsyncId();
            if (r.had) {
              r.als.storeMap.set(id, { store: r.value, active: true });
            } else {
              r.als.storeMap.delete(id);
            }
          }
        }
      };
    }
  }

  return AsyncLocalStorage;
})"#;

fn create_async_resource_constructor<'js>(ctx: &Ctx<'js>) -> Result<Value<'js>> {
    let factory: Function = ctx.eval(ASYNC_RESOURCE_FACTORY_JS)?;
    let allocate_native = Function::new(ctx.clone(), async_resource_allocate)?;
    let emit_init_native = Function::new(ctx.clone(), async_resource_emit_init)?;
    let before_native = Function::new(ctx.clone(), async_resource_before)?;
    let after_native = Function::new(ctx.clone(), async_resource_after)?;
    let destroy_native = Function::new(ctx.clone(), async_resource_destroy)?;
    let execution_fn = Function::new(ctx.clone(), execution_async_id)?;

    factory.call((
        allocate_native,
        emit_init_native,
        before_native,
        after_native,
        destroy_native,
        execution_fn,
        lexe_utils::error::validators(ctx)?,
    ))
}

pub fn configure_context_frames(ctx: &Ctx<'_>, enabled: bool) -> Result<()> {
    let state = ctx.userdata::<RefCell<AsyncHookState>>().or_throw(ctx)?;
    state.borrow_mut().context_frames = enabled;
    Ok(())
}

/// The internal diagnostics module and public AsyncLocalStorage share the
/// same frame constructor. No global JS property is needed to communicate it.
pub fn context_frame<'js>(ctx: &Ctx<'js>) -> Result<Function<'js>> {
    let state = ctx.userdata::<RefCell<AsyncHookState>>().or_throw(ctx)?;
    if let Some(frame) = state.borrow().frame_constructor.clone() {
        return Ok(frame);
    }
    let enabled = state.borrow().context_frames;
    let factory: Function = ctx.eval(include_str!("async_context_frame.js"))?;
    let frame: Function = factory.call((
        enabled,
        Func::from(execution_async_id),
        Func::from(register_internal_hook),
        Func::from(set_internal_consumer_count),
    ))?;
    state.borrow_mut().frame_constructor = Some(frame.clone());
    Ok(frame)
}

fn create_async_local_storage_constructor<'js>(
    ctx: &Ctx<'js>,
    resource: &Value<'js>,
) -> Result<Value<'js>> {
    if ctx
        .userdata::<RefCell<AsyncHookState>>()
        .or_throw(ctx)?
        .borrow()
        .context_frames
    {
        let factory: Function = ctx.eval(include_str!("async_local_storage.js"))?;
        return factory.call((
            context_frame(ctx)?,
            resource.clone(),
            lexe_utils::error::validators(ctx)?,
        ));
    }
    // Explicit --no-async-context-frame keeps the per-store hook path.
    let factory: Function = ctx.eval(ASYNC_LOCAL_STORAGE_FACTORY_JS)?;
    let execution_fn = Function::new(ctx.clone(), execution_async_id)?;
    let register_fn = Function::new(ctx.clone(), register_internal_hook)?;
    let consumer_fn = Function::new(ctx.clone(), set_internal_consumer_count)?;
    let invalid: Function = lexe_utils::error::validators(ctx)?.get("invalidType")?;
    factory.call((execution_fn, register_fn, consumer_fn, invalid))
}

const ASYNC_WRAP_PROVIDERS: &[(&str, i32)] = &[
    ("NONE", 0),
    ("DIRHANDLE", 1),
    ("DNSCHANNEL", 2),
    ("ELDHISTOGRAM", 3),
    ("FILEHANDLE", 4),
    ("FILEHANDLECLOSEREQ", 5),
    ("BLOBREADER", 6),
    ("FSEVENTWRAP", 7),
    ("FSREQCALLBACK", 8),
    ("FSREQPROMISE", 9),
    ("GETADDRINFOREQWRAP", 10),
    ("GETNAMEINFOREQWRAP", 11),
    ("HEAPSNAPSHOT", 12),
    ("HTTP2SESSION", 13),
    ("HTTP2STREAM", 14),
    ("HTTP2PING", 15),
    ("HTTP2SETTINGS", 16),
    ("HTTPINCOMINGMESSAGE", 17),
    ("HTTPCLIENTREQUEST", 18),
    ("JSSTREAM", 19),
    ("JSUDPWRAP", 20),
    ("MESSAGEPORT", 21),
    ("PIPECONNECTWRAP", 22),
    ("PIPESERVERWRAP", 23),
    ("PIPEWRAP", 24),
    ("PROCESSWRAP", 25),
    ("PROMISE", 26),
    ("QUERYWRAP", 27),
    ("QUIC_ENDPOINT", 28),
    ("QUIC_LOGSTREAM", 29),
    ("QUIC_PACKET", 30),
    ("QUIC_SESSION", 31),
    ("QUIC_STREAM", 32),
    ("QUIC_UDP", 33),
    ("SHUTDOWNWRAP", 34),
    ("SIGNALWRAP", 35),
    ("STATWATCHER", 36),
    ("STREAMPIPE", 37),
    ("TCPCONNECTWRAP", 38),
    ("TCPSERVERWRAP", 39),
    ("TCPWRAP", 40),
    ("TTYWRAP", 41),
    ("UDPSENDWRAP", 42),
    ("UDPWRAP", 43),
    ("SIGINTWATCHDOG", 44),
    ("WORKER", 45),
    ("WORKERHEAPSNAPSHOT", 46),
    ("WORKERHEAPSTATISTICS", 47),
    ("WRITEWRAP", 48),
    ("ZLIB", 49),
    ("CHECKPRIMEREQUEST", 50),
    ("PBKDF2REQUEST", 51),
    ("KEYPAIRGENREQUEST", 52),
    ("KEYGENREQUEST", 53),
    ("KEYEXPORTREQUEST", 54),
    ("CIPHERREQUEST", 55),
    ("DERIVEBITSREQUEST", 56),
    ("HASHREQUEST", 57),
    ("RANDOMBYTESREQUEST", 58),
    ("RANDOMPRIMEREQUEST", 59),
    ("SCRYPTREQUEST", 60),
    ("SIGNREQUEST", 61),
    ("TLSWRAP", 62),
    ("VERIFYREQUEST", 63),
];

fn create_async_wrap_providers<'js>(ctx: &Ctx<'js>) -> Result<Value<'js>> {
    let entries: Vec<String> = ASYNC_WRAP_PROVIDERS
        .iter()
        .map(|(k, v)| format!("{k}: {v}"))
        .collect();
    let script = format!(
        "Object.freeze(Object.assign(Object.create(null), {{ {} }}))",
        entries.join(", ")
    );
    ctx.eval(script)
}

pub struct AsyncHooksModule;

impl ModuleDef for AsyncHooksModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare("asyncWrapProviders")?;
        declare.declare("createHook")?;
        declare.declare("currentId")?;
        declare.declare("executionAsyncId")?;
        declare.declare("executionAsyncResource")?;
        declare.declare("triggerAsyncId")?;
        declare.declare("AsyncResource")?;
        declare.declare("AsyncLocalStorage")?;
        declare.declare("default")?;

        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        let async_resource = create_async_resource_constructor(ctx)?;
        let async_local_storage = create_async_local_storage_constructor(ctx, &async_resource)?;
        let wrap_providers = create_async_wrap_providers(ctx)?;

        export_default(ctx, exports, |default| {
            default.set("asyncWrapProviders", wrap_providers)?;
            default.set("AsyncResource", async_resource)?;
            let define: Function = ctx.eval(
                r#"(function (mod, storage) {
              Object.defineProperty(mod, "AsyncLocalStorage", {
                enumerable: true, configurable: true, get() { return storage; },
              });
            })"#,
            )?;
            define.call::<_, ()>((default.clone(), async_local_storage))?;
            default.set("createHook", create_hook(ctx)?)?;
            default.set("currentId", Func::from(current_id))?;
            default.set("executionAsyncId", Func::from(execution_async_id))?;
            default.set(
                "executionAsyncResource",
                Func::from(execution_async_resource),
            )?;
            default.set("triggerAsyncId", Func::from(trigger_async_id))?;

            Ok(())
        })?;

        Ok(())
    }
}

impl From<AsyncHooksModule> for ModuleInfo<AsyncHooksModule> {
    fn from(val: AsyncHooksModule) -> Self {
        ModuleInfo {
            name: "async_hooks",
            module: val,
        }
    }
}

pub fn init(ctx: &Ctx<'_>) -> Result<()> {
    let global = ctx.globals();

    let _ = ctx.store_userdata(RefCell::new(AsyncHookState::default()));
    let _ = ctx.store_userdata(RefCell::new(AsyncHookIds::default()));
    let _ = ctx.store_userdata(AsyncTrackingState::default());
    let _ = ctx.store_userdata(lexe_hooking::PromiseObservers::default());

    global.set("invokeAsyncHook", Func::from(dispatch_provider))?;

    init_finalization_registry(ctx)?;

    Ok(())
}

fn dispatch_provider<'js>(
    ctx: Ctx<'js>,
    phase: String,
    provider: String,
    uid: usize,
    resource: rquickjs::prelude::Opt<Object<'js>>,
) -> Result<()> {
    let phase = match phase.as_str() {
        "init" => PromiseHookType::Init,
        "before" => PromiseHookType::Before,
        "after" => PromiseHookType::After,
        "resolve" => PromiseHookType::Resolve,
        "destroy" => {
            let id = remove_id_map(&ctx, uid)?;
            if id.0 != 0 {
                dispatch_destroy_hooks(&ctx, id.0)?;
            }
            return Ok(());
        },
        _ => return Ok(()),
    };
    invoke_async_hook(
        &ctx,
        phase,
        &provider,
        uid,
        None,
        resource.0.map(Object::into_value),
    )?;
    Ok(())
}

// Unhandled rejections run in the rejected promise's context, without
// invoking before/after a second time for the same reaction.
pub fn in_rejection_context<'js>(
    ctx: Ctx<'js>,
    promise: Object<'js>,
    emit: Function<'js>,
) -> Result<()> {
    let key = unsafe { qjs::JS_VALUE_GET_PTR(promise.as_raw()) } as usize;
    let id = get_id_map(&ctx, key)?;
    if id.0 == 0 {
        return emit.call(());
    }
    push_async_context(&ctx, id, Some(promise))?;
    let result = emit.call(());
    pop_async_context(&ctx)?;
    result
}

/// Always install the Promise hook when the async-hooks feature is enabled.
/// The hook itself has a fast path when no consumers need tracking.
pub fn promise_hook_tracker() -> PromiseHook {
    Box::new(|ctx, phase, promise, parent| {
        let dispatcher = ctx
            .userdata::<lexe_hooking::PromiseObservers>()
            .and_then(|observers| observers.0.borrow().clone());
        if let Some(dispatcher) = dispatcher {
            let kind = match phase {
                PromiseHookType::Init => "init",
                PromiseHookType::Before => "before",
                PromiseHookType::After => "after",
                PromiseHookType::Resolve => "settled",
            };
            // Clone before entering JS. A callback can unsubscribe itself.
            if let Err(error) = dispatcher.call::<_, ()>((kind, promise.clone(), parent.clone())) {
                if error.is_exception() {
                    let _ = ctx.catch();
                }
            }
        }
        let _ = promise_event(&ctx, phase, promise, parent);
    })
}

// Lazily assign an identity to an existing promise. Enabling a hook between
// .then() and its callback must not synthesize an init event for either.
fn identify_promise<'js>(
    ctx: &Ctx<'js>,
    promise: Value<'js>,
    key: usize,
) -> Result<(AsyncId, TriggerAsyncId)> {
    let id = get_id_map(ctx, key)?;
    if id.0 != 0 {
        return Ok(id);
    }
    let id = insert_id_map(ctx, key, None)?;
    register_finalization_registry(ctx, promise, key, Some(id.0))?;
    Ok(id)
}

fn promise_event<'js>(
    ctx: &Ctx<'js>,
    phase: PromiseHookType,
    promise: Value<'js>,
    parent: Value<'js>,
) -> Result<()> {
    let active = lexe_hooking::is_async_tracking_active(ctx) || events::enabled(ASYNC_GROUP);
    let ptr = |obj: &Object| unsafe { qjs::JS_VALUE_GET_PTR(obj.as_raw()) } as usize;
    let Some(object) = promise.as_object() else {
        return Ok(());
    };
    let key = ptr(object);
    if phase == PromiseHookType::Init {
        if !active {
            // An address can be reused before its pending finalizer runs.
            if let Some(ids) = ctx.userdata::<RefCell<AsyncHookIds>>() {
                if !ids.borrow().id_map.is_empty() {
                    ids.borrow_mut().id_map.remove(&key);
                }
            }
            return Ok(());
        }
        let parent_key = parent.as_object().map(ptr);
        if let Some(parent_key) = parent_key {
            identify_promise(ctx, parent, parent_key)?;
        }
        let id = invoke_async_hook(
            ctx,
            phase,
            "PROMISE",
            key,
            parent_key,
            Some(promise.clone()),
        )?;
        register_finalization_registry(ctx, promise, key, Some(id.0))?;
        return Ok(());
    }

    if phase == PromiseHookType::After {
        let temporary = ctx
            .userdata::<RefCell<AsyncHookIds>>()
            .or_throw(ctx)?
            .borrow_mut()
            .temporary_promises
            .pop_if(|(target, _)| *target == key);
        if let Some((_, id)) = temporary {
            async_resource_after(ctx.clone(), id)?;
            let state = ctx.userdata::<RefCell<AsyncHookState>>().or_throw(ctx)?;
            let hooks = collect_internal_hooks(&state.borrow(), HookKind::Destroy);
            for hook in hooks {
                hook.call::<_, ()>((id,))?;
            }
            return Ok(());
        }
    }
    let id = if active {
        identify_promise(ctx, promise.clone(), key)?
    } else {
        get_id_map(ctx, key)?
    };
    if id.0 == 0 {
        // enterWith() can first be used in a previously scheduled callback.
        // Only ALS needs a temporary scope while all hooks are disabled.
        if phase == PromiseHookType::Before
            && ctx
                .userdata::<RefCell<AsyncHookState>>()
                .is_some_and(|state| !state.borrow().internal_hooks.is_empty())
        {
            let temporary = {
                let ids = ctx.userdata::<RefCell<AsyncHookIds>>().or_throw(ctx)?;
                let mut ids = ids.borrow_mut();
                let id = allocate_async_id(&mut ids);
                ids.temporary_promises.push((key, id));
                (id, ids.current_id.0 as TriggerAsyncId)
            };
            push_async_context(ctx, temporary, promise.into_object())?;
        }
        return Ok(());
    }
    if phase == PromiseHookType::After && execution_async_id(ctx.clone())? != id.0 {
        // Hooks were enabled by the reaction itself. There was no before.
        push_async_context(ctx, id, Some(object.clone()))?;
    }
    invoke_async_hook(ctx, phase, "PROMISE", key, None, Some(promise))?;
    Ok(())
}

fn invoke_async_hook<'js>(
    ctx: &Ctx<'js>,
    type_: PromiseHookType,
    async_type: &str,
    object: usize,
    parent: Option<usize>,
    resource: Option<Value<'js>>,
) -> Result<(AsyncId, TriggerAsyncId)> {
    let id = if type_ == PromiseHookType::Init {
        insert_id_map(ctx, object, parent)?
    } else {
        get_id_map(ctx, object)?
    };
    if id.0 == 0 {
        return Ok(id);
    }
    match type_ {
        PromiseHookType::Init => {
            let resource = match resource.and_then(Value::into_object) {
                Some(object) => object,
                None => Object::new(ctx.clone())?,
            };
            if async_type != "PROMISE" {
                // Explicit providers release this reference on destroy.
                // Promises are instead supplied by QuickJS on every hook.
                ctx.userdata::<RefCell<AsyncHookIds>>()
                    .or_throw(ctx)?
                    .borrow_mut()
                    .fallback_resources
                    .insert(id.0, resource.clone());
            }
            async_resource_emit_init(ctx.clone(), resource, async_type.into(), id.0, id.1)?;
        },
        PromiseHookType::Before => {
            let object = resource.and_then(Value::into_object).or_else(|| {
                ctx.userdata::<RefCell<AsyncHookIds>>()?
                    .borrow()
                    .fallback_resources
                    .get(&id.0)
                    .cloned()
            });
            async_resource_before(ctx.clone(), id.0, id.1, object)?;
        },
        PromiseHookType::After => async_resource_after(ctx.clone(), id.0)?,
        PromiseHookType::Resolve => {
            let state = ctx.userdata::<RefCell<AsyncHookState>>().or_throw(ctx)?;
            let hooks = collect_enabled_user_hooks(&state.borrow(), HookKind::PromiseResolve);
            drop(state);
            dispatch_user(ctx, hooks, || (id.0,))?;
        },
    }
    Ok(id)
}

fn insert_id_map(
    ctx: &Ctx<'_>,
    target: usize,
    parent: Option<usize>,
) -> Result<(AsyncId, TriggerAsyncId)> {
    let bind_ids = ctx.userdata::<RefCell<AsyncHookIds>>().or_throw(ctx)?;
    let mut ids = bind_ids.borrow_mut();
    let async_id = allocate_async_id(&mut ids);
    let trigger_id = parent
        .and_then(|tid| ids.id_map.get(&tid).map(|id| id.0 as TriggerAsyncId))
        .unwrap_or(ids.current_id.0 as TriggerAsyncId);
    ids.id_map.insert(target, (async_id, trigger_id));
    Ok((async_id, trigger_id))
}

fn get_id_map(ctx: &Ctx<'_>, target: usize) -> Result<(AsyncId, TriggerAsyncId)> {
    let bind_ids = ctx.userdata::<RefCell<AsyncHookIds>>().or_throw(ctx)?;
    let ids = bind_ids.borrow();
    Ok(*ids.id_map.get(&target).unwrap_or(&(0, 0)))
}

pub(crate) fn remove_id_map(ctx: &Ctx<'_>, target: usize) -> Result<(AsyncId, TriggerAsyncId)> {
    let bind_ids = ctx.userdata::<RefCell<AsyncHookIds>>().or_throw(ctx)?;
    let mut ids = bind_ids.borrow_mut();
    let removed = ids
        .id_map
        .remove_entry(&target)
        .map(|(_, (async_id, trigger_id))| (async_id, trigger_id))
        .unwrap_or((0, 0));
    if removed.0 != 0 {
        ids.fallback_resources.remove(&removed.0);
    }
    Ok(removed)
}

/// Like `remove_id_map`, but only removes the entry when it still maps to
/// `expected_async_id`. Used by finalizers so a stale (delayed) GC callback
/// for a freed object cannot delete a different, unrelated object's mapping
/// after the underlying pointer has been reused.
pub(crate) fn remove_id_map_if_matches(
    ctx: &Ctx<'_>,
    target: usize,
    expected_async_id: AsyncId,
) -> Result<(AsyncId, TriggerAsyncId)> {
    let bind_ids = ctx.userdata::<RefCell<AsyncHookIds>>().or_throw(ctx)?;
    let mut ids = bind_ids.borrow_mut();
    let matches = ids
        .id_map
        .get(&target)
        .is_some_and(|(async_id, _)| *async_id == expected_async_id);
    if !matches {
        return Ok((0, 0));
    }
    let removed = ids
        .id_map
        .remove_entry(&target)
        .map(|(_, (async_id, trigger_id))| (async_id, trigger_id))
        .unwrap_or((0, 0));
    if removed.0 != 0 {
        ids.fallback_resources.remove(&removed.0);
    }
    Ok(removed)
}

pub(crate) fn dispatch_destroy_hooks(ctx: &Ctx<'_>, async_id: AsyncId) -> Result<()> {
    if let Some(bind_ids) = ctx.userdata::<RefCell<AsyncHookIds>>() {
        let mut ids = bind_ids.borrow_mut();
        ids.fallback_resources.remove(&async_id);
        if let Some(name) = ids.trace_names.remove(&async_id) {
            events::emit(ASYNC_GROUP, &name, 'e', Some(async_id), || json!({}));
        }
    }
    let (internal_fns, queued) = {
        let bind_state = ctx.userdata::<RefCell<AsyncHookState>>().or_throw(ctx)?;
        let mut state = bind_state.borrow_mut();
        let internal = collect_internal_hooks(&state, HookKind::Destroy);
        let queued = if state.hooks.iter().any(|h| h.destroy.is_some()) {
            state.pending_destroy.push(async_id);
            state.pending_destroy.len()
        } else {
            0
        };
        (internal, queued)
    };
    for func in internal_fns {
        let _ = func.call::<_, ()>((async_id,));
    }
    // Public destroy hooks run after ticks and microtasks, never inside the
    // resource destructor. Bound the queue even in a long chain of promises.
    if queued == 1 {
        let flush = Function::new(ctx.clone(), flush_destroy_hooks)?;
        lexe_utils::ctx::enqueue_host_job(ctx.clone(), flush, true)?;
    } else if queued == 16_385 {
        Function::new(ctx.clone(), flush_destroy_hooks)?.defer(())?;
    }
    Ok(())
}

/// A follow-up I/O callback can finish synchronously in the same Rust poll.
/// Preserve the intervening host checkpoint when JS can observe destruction.
pub fn has_pending_destroy_hooks(ctx: &Ctx<'_>) -> bool {
    ctx.userdata::<RefCell<AsyncHookState>>()
        .is_some_and(|state| !state.borrow().pending_destroy.is_empty())
}

fn flush_destroy_hooks(ctx: Ctx<'_>) -> Result<()> {
    let bind_state = ctx.userdata::<RefCell<AsyncHookState>>().or_throw(&ctx)?;
    let pending = std::mem::take(&mut bind_state.borrow_mut().pending_destroy);
    drop(bind_state);
    for id in pending {
        // A hook may disable itself or create more resources as it runs.
        let callbacks = collect_enabled_user_hooks(
            &ctx.userdata::<RefCell<AsyncHookState>>()
                .or_throw(&ctx)?
                .borrow(),
            HookKind::Destroy,
        );
        dispatch_user(&ctx, callbacks, || (id,))?;
    }
    Ok(())
}
