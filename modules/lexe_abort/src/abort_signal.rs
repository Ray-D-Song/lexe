// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{
    any::Any,
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock, RwLock,
    },
};

use lexe_events::{Emitter, EventEmitter, EventKey, EventList};
use lexe_exceptions::{DOMException, DOMExceptionName};
use lexe_utils::{
    clone_wire::{
        deserialize, register_native_codec, register_native_transfer_codec, serialize,
        CloneWirePayload, NativeCloneCodec, NativeTransferCodec,
    },
    event_loop::{self, wait_until_io_unref, EventLoopRef},
    mc_oneshot,
    primordials::{BasePrimordials, Primordial},
};
use rquickjs::{
    atom::PredefinedAtom,
    class::{Trace, Tracer},
    function::{Constructor, OnceFn, Opt},
    prelude::This,
    qjs, Array, Class, Ctx, Error, Exception, Function, JsLifetime, Object, Result, Undefined,
    Value,
};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

#[derive(Default)]
struct SharedAbortEntry {
    aborted: bool,
    reason: Option<CloneWirePayload>,
    watchers: Vec<UnboundedSender<Option<CloneWirePayload>>>,
}

static NEXT_ABORT_ID: AtomicU64 = AtomicU64::new(1);
static ABORT_HUB: OnceLock<Mutex<HashMap<u64, SharedAbortEntry>>> = OnceLock::new();

fn abort_hub() -> &'static Mutex<HashMap<u64, SharedAbortEntry>> {
    ABORT_HUB.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Clone)]
struct TransferredAbortSignalHandle {
    shared_id: u64,
}

#[derive(JsLifetime)]
pub(crate) struct SignalPrimordials<'js> {
    weak: Constructor<'js>,
    deref: Function<'js>,
    compose: Function<'js>,
    dependents: Function<'js>,
    retain: Function<'js>,
    release: Function<'js>,
    #[cfg(feature = "sleep-timers")]
    track_timer: Function<'js>,
}

impl<'js> Primordial<'js> for SignalPrimordials<'js> {
    fn new(ctx: &Ctx<'js>) -> Result<Self> {
        let weak: Constructor = ctx.globals().get("WeakRef")?;
        let proto: Object = weak.get(PredefinedAtom::Prototype)?;
        let lifecycle: Object = ctx.eval(include_str!("signal_lifecycle.js"))?;
        Ok(Self {
            weak,
            deref: proto.get("deref")?,
            compose: lifecycle.get("compose")?,
            dependents: lifecycle.get("dependents")?,
            retain: lifecycle.get("retain")?,
            release: lifecycle.get("release")?,
            #[cfg(feature = "sleep-timers")]
            track_timer: lifecycle.get("trackTimer")?,
        })
    }
}

#[derive(Clone)]
#[rquickjs::class]
pub struct AbortSignal<'js> {
    emitter: EventEmitter<'js>,
    pub aborted: bool,
    timed: bool,
    reason: Option<Value<'js>>,
    pub sender: mc_oneshot::Sender<Value<'js>>,
    pub transferable: bool,
    pub shared_id: Option<u64>,
    composite: bool,
    has_dependents: bool,
}

unsafe impl<'js> JsLifetime<'js> for AbortSignal<'js> {
    type Changed<'to> = AbortSignal<'to>;
}

impl<'js> Trace<'js> for AbortSignal<'js> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        if let Some(reason) = &self.reason {
            tracer.mark(reason);
        }
        self.emitter.trace(tracer);
        self.sender.trace(tracer);
    }
}

impl<'js> Emitter<'js> for AbortSignal<'js> {
    fn get_event_list(&self) -> Arc<RwLock<EventList<'js>>> {
        self.emitter.get_event_list()
    }

    fn listener_changed(this: Class<'js, Self>, key: &EventKey<'js>, added: bool) -> Result<()> {
        if !matches!(key, EventKey::String(name) if name.as_ref() == "abort") {
            return Ok(());
        }
        let signal = this.try_borrow()?;
        if signal.aborted || (!signal.timed && !signal.composite) {
            return Ok(());
        }
        drop(signal);
        let retain = SignalPrimordials::get(this.ctx())?.retain.clone();
        retain.call((this, added))
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl<'js> AbortSignal<'js> {
    #[qjs(constructor)]
    pub fn illegal_constructor(ctx: Ctx<'js>) -> Result<Self> {
        Err(lexe_utils::error::with_code(
            &ctx,
            Exception::throw_type(&ctx, "Illegal constructor"),
            "ERR_ILLEGAL_CONSTRUCTOR",
        ))
    }

    #[qjs(skip)]
    pub fn new() -> Self {
        let (sender, _) = mc_oneshot::channel::<Value<'js>>();
        Self {
            emitter: EventEmitter::new(),
            aborted: false,
            timed: false,
            reason: None,
            sender,
            transferable: false,
            shared_id: None,
            composite: false,
            has_dependents: false,
        }
    }

    // Native pipeTo cancellation is independent of the onabort IDL attribute.
    #[qjs(skip)]
    pub fn set_on_abort(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        listener: Function<'js>,
    ) -> Result<()> {
        Self::add_event_listener_str(this.0, &ctx, "abort", listener, false, false)?;
        Ok(())
    }

    #[qjs(skip)]
    pub fn remove_on_abort(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        listener: Function<'js>,
    ) -> Result<()> {
        Self::remove_event_listener_str(this.0, &ctx, "abort", listener)?;
        Ok(())
    }

    pub fn throw_if_aborted(&self, ctx: Ctx<'js>) -> Result<()> {
        if self.aborted {
            return Err(ctx.throw(
                self.reason
                    .clone()
                    .unwrap_or_else(|| Undefined.into_value(ctx.clone())),
            ));
        }
        Ok(())
    }

    #[qjs(static)]
    pub fn any(ctx: Ctx<'js>, signals: Opt<Value<'js>>) -> Result<Class<'js, Self>> {
        let invalid =
            || lexe_utils::error::invalid_arg(&ctx, "signals", "an iterable", signals.0.as_ref());
        let input = signals
            .0
            .as_ref()
            .and_then(Value::as_object)
            .ok_or_else(invalid)?;
        if !input.contains_key(PredefinedAtom::SymbolIterator)? {
            return Err(invalid());
        }
        let from = BasePrimordials::get(&ctx)?.function_array_from.clone();
        let values: Array = from.call((input.clone(),))?;
        let mut reason = None;
        for (index, value) in values.iter::<Value>().enumerate() {
            let value = value?;
            let signal = Class::<Self>::from_value(&value).map_err(|_| {
                let received = lexe_utils::error::describe_argument(Some(&value));
                let msg = format!("The \"signals[{index}]\" argument must be an instance of AbortSignal. Received {received}");
                lexe_utils::error::with_code(&ctx, Exception::throw_type(&ctx, &msg), "ERR_INVALID_ARG_TYPE")
            })?;
            let mut origin = signal.try_borrow_mut()?;
            if origin.aborted {
                if reason.is_none() {
                    reason = origin.reason();
                }
            } else if !origin.composite {
                // Composites point directly at their original sources.
                origin.has_dependents = true;
            }
        }
        // Validate the whole input before returning an already aborted signal.
        if reason.is_some() {
            return Self::abort(ctx, Opt(reason));
        }
        let result = Class::instance(ctx.clone(), Self::new())?;
        result.borrow_mut().composite = true;
        SignalPrimordials::get(&ctx)?
            .compose
            .call::<_, ()>((result.clone(), values))?;
        Ok(result)
    }

    // Reflect.get on a forwarding proxy calls the native accessor with the
    // proxy as receiver. Only unwrap it here, after any user get trap ran.
    #[qjs(skip)]
    fn receiver(value: Value<'js>) -> Result<Class<'js, Self>> {
        Class::from_value(&lexe_utils::object::proxy_target(&value)?)
    }

    #[qjs(get, enumerable, configurable, rename = "aborted")]
    fn get_aborted(this: This<Value<'js>>) -> Result<bool> {
        Ok(Self::receiver(this.0)?.try_borrow()?.aborted())
    }

    #[qjs(get, configurable, rename = "reason")]
    fn get_reason(this: This<Value<'js>>) -> Result<Option<Value<'js>>> {
        Ok(Self::receiver(this.0)?.try_borrow()?.reason())
    }

    #[qjs(skip)]
    pub fn aborted(&self) -> bool {
        self.aborted
    }

    #[qjs(skip)]
    pub fn reason(&self) -> Option<Value<'js>> {
        self.reason.clone()
    }

    #[qjs(skip)]
    pub fn set_reason(&mut self, reason: Opt<Value<'js>>) {
        match reason.0 {
            Some(new_reason) if !new_reason.is_undefined() => self.reason.replace(new_reason),
            _ => self.reason.take(),
        };
    }

    #[qjs(skip)]
    pub fn send_aborted(this: This<Class<'js, Self>>, ctx: Ctx<'js>) -> Result<()> {
        let initial = this.try_borrow()?.reason();
        let reason =
            get_reason_or_dom_exception(&ctx, initial.as_ref(), DOMExceptionName::AbortError)?;
        let mut targets = vec![this.0];
        if targets[0].try_borrow()?.has_dependents {
            let dependents: Vec<Class<Self>> = SignalPrimordials::get(&ctx)?
                .dependents
                .call((targets[0].clone(),))?;
            for signal in dependents {
                if !signal.try_borrow()?.aborted {
                    targets.push(signal);
                }
            }
        }
        // A listener on the source can reenter through another controller.
        // Assign all reasons before invoking the first listener.
        for target in &targets {
            let mut signal = target.try_borrow_mut()?;
            signal.aborted = true;
            signal.reason = Some(reason.clone());
            let release = signal.timed || signal.composite;
            drop(signal);
            if release {
                SignalPrimordials::get(&ctx)?
                    .release
                    .call::<_, ()>((target.clone(),))?;
            }
        }
        for target in targets {
            Self::dispatch_abort(&ctx, target, reason.clone())?;
        }
        Ok(())
    }

    #[qjs(skip)]
    fn dispatch_abort(ctx: &Ctx<'js>, target: Class<'js, Self>, reason: Value<'js>) -> Result<()> {
        let shared_id = {
            let signal = target.try_borrow()?;
            signal.sender.send(reason.clone());
            signal.shared_id
        };
        if let Some(id) = shared_id {
            let wire_reason = serialize(ctx, reason, Opt(None)).ok();
            let watchers = {
                let mut map = abort_hub().lock().unwrap();
                if let Some(entry) = map.get_mut(&id) {
                    if !entry.aborted {
                        entry.aborted = true;
                        entry.reason = wire_reason.clone();
                        std::mem::take(&mut entry.watchers)
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                }
            };
            for tx in watchers {
                let _ = tx.send(wire_reason.clone());
            }
        }

        let event = lexe_events::event::Event::trusted("abort");
        let event = Class::instance(ctx.clone(), event)?;
        Self::evt_dispatch_event(This(target.into_inner()), ctx.clone(), event.into_value())?;
        Ok(())
    }

    #[qjs(static)]
    pub fn abort(ctx: Ctx<'js>, reason: Opt<Value<'js>>) -> Result<Class<'js, Self>> {
        let mut signal = Self::new();
        signal.set_reason(reason);
        let instance = Class::instance(ctx.clone(), signal)?;
        Self::send_aborted(This(instance.clone()), ctx)?;
        Ok(instance)
    }

    #[qjs(static)]
    pub fn timeout(ctx: Ctx<'js>, milliseconds: u64) -> Result<Class<'js, Self>> {
        let mut signal = Self::new();
        signal.timed = true;
        let signal_instance = Class::instance(ctx.clone(), signal)?;
        let weak: Object = SignalPrimordials::get(&ctx)?
            .weak
            .construct((signal_instance.clone(),))?;
        let cb = Function::new(
            ctx.clone(),
            OnceFn::from(move |ctx: Ctx<'js>| {
                let signal: Option<Class<Self>> =
                    SignalPrimordials::get(&ctx)?.deref.call((This(weak),))?;
                if let Some(signal) = signal {
                    let error =
                        get_reason_or_dom_exception(&ctx, None, DOMExceptionName::TimeoutError)?;
                    signal.try_borrow_mut()?.set_reason(Opt(Some(error)));
                    Self::send_aborted(This(signal), ctx)?;
                }
                Ok::<_, Error>(())
            }),
        )?;

        #[cfg(feature = "sleep-timers")]
        {
            // AbortSignal.timeout() must not keep the event loop alive on its own.
            let handle = lexe_timers::set_timeout_interval(
                &ctx,
                cb,
                milliseconds,
                lexe_utils::provider::ProviderType::Timeout,
                false,
            )?;
            SignalPrimordials::get(&ctx)?
                .track_timer
                .call::<_, ()>((signal_instance.clone(), handle))?;
        }
        #[cfg(all(not(feature = "sleep-timers"), feature = "sleep-tokio"))]
        {
            use lexe_utils::ctx::CtxExtension;
            ctx.clone().spawn_exit_simple(async move {
                tokio::time::sleep(std::time::Duration::from_millis(milliseconds)).await;
                cb.call::<_, ()>(())?;
                Ok(())
            });
        }
        #[cfg(all(not(feature = "sleep-tokio"), not(feature = "sleep-timers")))]
        {
            compile_error!("Either the `sleep-tokio` or `sleep-timers` feature must be enabled")
        }

        Ok(signal_instance)
    }
}

fn get_reason_or_dom_exception<'js>(
    ctx: &Ctx<'js>,
    reason: Option<&Value<'js>>,
    name: DOMExceptionName,
) -> Result<Value<'js>> {
    let reason = if let Some(reason) = reason {
        reason.clone()
    } else {
        let message = match name {
            DOMExceptionName::AbortError => "This operation was aborted",
            DOMExceptionName::TimeoutError => "The operation was aborted due to timeout",
            _ => "",
        };
        let ex = DOMException::new_with_name(ctx, name, message.into())?;
        ex
    };
    Ok(reason)
}

fn ensure_shared_id<'js>(ctx: &Ctx<'js>, signal: &Class<'js, AbortSignal<'js>>) -> u64 {
    let mut borrow = signal.borrow_mut();
    if let Some(id) = borrow.shared_id {
        return id;
    }
    let id = NEXT_ABORT_ID.fetch_add(1, Ordering::Relaxed);
    borrow.shared_id = Some(id);
    let aborted = borrow.aborted;
    let reason = borrow
        .reason
        .clone()
        .and_then(|r| serialize(ctx, r, Opt(None)).ok());
    drop(borrow);
    abort_hub().lock().unwrap().insert(
        id,
        SharedAbortEntry {
            aborted,
            reason,
            watchers: Vec::new(),
        },
    );
    id
}

pub fn make_signal_transferable<'js>(
    ctx: &Ctx<'js>,
    signal: Class<'js, AbortSignal<'js>>,
) -> Result<Class<'js, AbortSignal<'js>>> {
    signal.borrow_mut().transferable = true;
    ensure_shared_id(ctx, &signal);
    Ok(signal)
}

fn build_transferred_signal<'js>(ctx: &Ctx<'js>, shared_id: u64) -> Result<Value<'js>> {
    let (already_aborted, reason_wire) = {
        let map = abort_hub().lock().unwrap();
        match map.get(&shared_id) {
            Some(entry) => (entry.aborted, entry.reason.clone()),
            None => (false, None),
        }
    };

    let mut sig = AbortSignal::new();
    sig.transferable = true;
    sig.shared_id = Some(shared_id);

    if already_aborted {
        sig.aborted = true;
        let reason_val = match reason_wire {
            Some(ref wire) => deserialize(ctx, wire)?,
            None => {
                let ex = DOMException::new_with_name(
                    ctx,
                    DOMExceptionName::AbortError,
                    "This operation was aborted".into(),
                )?;
                ex
            },
        };
        sig.reason = Some(reason_val);
        return Ok(Class::instance(ctx.clone(), sig)?.into_value());
    }

    let instance = Class::instance(ctx.clone(), sig)?;
    let (tx, mut rx) = unbounded_channel::<Option<CloneWirePayload>>();
    {
        let mut map = abort_hub().lock().unwrap();
        let entry = map.entry(shared_id).or_default();
        if entry.aborted {
            let reason_wire = entry.reason.clone();
            drop(map);
            let reason_val = match reason_wire {
                Some(ref wire) => deserialize(ctx, wire)?,
                None => {
                    let ex = DOMException::new_with_name(
                        ctx,
                        DOMExceptionName::AbortError,
                        "This operation was aborted".into(),
                    )?;
                    ex
                },
            };
            instance.borrow_mut().set_reason(Opt(Some(reason_val)));
            AbortSignal::send_aborted(This(instance.clone()), ctx.clone())?;
            return Ok(instance.into_value());
        }
        entry.watchers.push(tx);
    }

    let rt_ptr = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
    let loop_ref = EventLoopRef::new_unreferenced(event_loop::rt_key_from_ptr(rt_ptr as *mut _));
    let ctx_clone = ctx.clone();
    let sig_clone = instance.clone();
    ctx.spawn(async move {
        tokio::select! {
            maybe = rx.recv() => {
                if let Some(reason_opt) = maybe {
                    if !sig_clone.borrow().aborted {
                        if let Some(wire) = reason_opt {
                            if let Ok(val) = deserialize(&ctx_clone, &wire) {
                                sig_clone.borrow_mut().set_reason(Opt(Some(val)));
                            }
                        }
                        let _ = AbortSignal::send_aborted(This(sig_clone), ctx_clone);
                    }
                }
            }
            _ = wait_until_io_unref(Arc::clone(&loop_ref)) => {}
        }
    });

    Ok(instance.into_value())
}

fn throw_data_clone_err<'js>(ctx: &Ctx<'js>, msg: &str) -> Error {
    if let Ok(dom_ctor) = ctx
        .globals()
        .get::<_, rquickjs::function::Constructor>("DOMException")
    {
        if let Ok(obj) = dom_ctor.construct::<_, rquickjs::Object<'js>>((msg, "DataCloneError")) {
            return ctx.throw(obj.into_value());
        }
    }
    Exception::throw_type(ctx, msg)
}

fn extract_abort_signal_handle<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    for_wire: bool,
) -> Result<Option<Arc<dyn Any + Send + Sync>>> {
    let Ok(cls) = Class::<AbortSignal<'js>>::from_value(value) else {
        return Ok(None);
    };
    if !cls.try_borrow()?.transferable {
        return Ok(None);
    }
    let shared_id = if for_wire {
        ensure_shared_id(ctx, &cls)
    } else {
        0
    };
    Ok(Some(Arc::new(TransferredAbortSignalHandle { shared_id })))
}

fn rebuild_abort_signal_value<'js>(
    ctx: &Ctx<'js>,
    handle: &Arc<dyn Any + Send + Sync>,
) -> Result<Option<Value<'js>>> {
    let Some(transferred) = handle.downcast_ref::<TransferredAbortSignalHandle>() else {
        return Ok(None);
    };
    Ok(Some(build_transferred_signal(ctx, transferred.shared_id)?))
}

fn transfer_abort_signal<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    _for_wire: bool,
) -> Result<Option<Value<'js>>> {
    let Ok(cls) = Class::<AbortSignal<'js>>::from_value(value) else {
        return Ok(None);
    };
    if !cls.try_borrow()?.transferable {
        return Err(throw_data_clone_err(
            ctx,
            "AbortSignal could not be transferred.",
        ));
    }
    // The source remains usable and may be shared with multiple recipients.
    let shared_id = ensure_shared_id(ctx, &cls);
    Ok(Some(build_transferred_signal(ctx, shared_id)?))
}

pub fn register_codecs() {
    register_native_codec(NativeCloneCodec {
        name: "AbortSignal",
        transfer_only: true,
        try_extract: extract_abort_signal_handle,
        try_rebuild: rebuild_abort_signal_value,
    });
    register_native_transfer_codec(NativeTransferCodec {
        commit: None,
        name: "AbortSignal",
        try_transfer: transfer_abort_signal,
    });
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use lexe_test::test_async_with;

    use super::*;

    #[cfg(feature = "sleep-timers")]
    #[tokio::test]
    async fn test_abort_signal() {
        test_async_with(|ctx| {
            crate::init(&ctx).unwrap();
            lexe_timers::init(&ctx).unwrap();
            Box::pin(async move {
                // Keep a referenced timer alive so the timer loop runs while testing unref'd AbortSignal.timeout.
                let keep_alive = lexe_timers::set_timeout_interval(
                    &ctx,
                    Function::new(ctx.clone(), || Ok::<_, Error>(())).unwrap(),
                    500,
                    lexe_utils::provider::ProviderType::Timeout,
                    true,
                )
                .unwrap();

                let signal = AbortSignal::timeout(ctx.clone(), 5).unwrap();
                assert!(!signal.borrow().aborted());

                tokio::time::sleep(Duration::from_millis(50)).await;

                assert!(signal.borrow().aborted());
                let reason = signal.borrow().reason().unwrap();
                let reason = reason.as_object().unwrap();
                assert_eq!(reason.get::<_, String>("name").unwrap(), "TimeoutError");
                assert_eq!(reason.get::<_, u8>("code").unwrap(), 23);

                let clear_timeout: Function = ctx.globals().get("clearTimeout").unwrap();
                clear_timeout.call::<_, ()>((keep_alive,)).unwrap();
                let unref_only = AbortSignal::timeout(ctx.clone(), 10_000).unwrap();
                let _ = unref_only;
                let rt_ptr = unsafe { rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
                let rt_key =
                    lexe_utils::event_loop::rt_key_from_ptr(rt_ptr as *mut std::ffi::c_void);
                assert!(!lexe_utils::event_loop::has_refed_handles(rt_key));
                lexe_timers::discard_all_timers_on_process_exit(&ctx, rt_ptr).unwrap();
            })
        })
        .await;
    }
}
