// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
#![allow(
    clippy::mutable_key_type,
    clippy::for_kv_map,
    clippy::new_without_default
)]
use std::{
    cell::Cell,
    rc::Rc,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, OnceLock, RwLock,
    },
    time::Instant,
};

use lexe_utils::{
    error::ErrorExtensions, module::ModuleInfo, object::ObjectExt, result::ResultExt,
};
use rquickjs::{
    class::{JsClass, Trace, Tracer},
    function::Args,
    module::{Declarations, Exports, ModuleDef},
    prelude::{Func, Opt, Rest, This},
    CatchResultExt, Class, Ctx, Exception, Function, JsLifetime, Object, Result,
    String as JsString, Symbol, Value,
};
use tracing::trace;

use self::{custom_event::CustomEvent, event::Event, event_target::EventTarget};

pub mod close_event;
pub mod custom_event;
pub mod error_event;
pub mod event;
pub mod event_target;
pub mod message_event;
pub mod progress_event;

pub use close_event::CloseEvent;
pub use error_event::ErrorEvent;
pub use message_event::MessageEvent;
pub use progress_event::ProgressEvent;

static EVENT_TIME_ORIGIN: OnceLock<Instant> = OnceLock::new();

fn event_now_ms() -> f64 {
    EVENT_TIME_ORIGIN
        .get_or_init(Instant::now)
        .elapsed()
        .as_secs_f64()
        * 1000.0
}

#[derive(Clone, Debug)]
pub enum EventKey<'js> {
    Symbol(Symbol<'js>),
    String(Rc<str>),
}

impl<'js> EventKey<'js> {
    fn from_value(_ctx: &Ctx, value: Value<'js>) -> Result<Self> {
        if let Some(sym) = value.as_symbol() {
            return Ok(EventKey::Symbol(sym.clone()));
        }
        let key: rquickjs::Coerced<String> = value.get()?;
        Ok(EventKey::String(key.0.into()))
    }
}

impl Eq for EventKey<'_> {}

impl PartialEq for EventKey<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (EventKey::Symbol(symbol1), EventKey::Symbol(symbol2)) => symbol1 == symbol2,
            (EventKey::String(str1), EventKey::String(str2)) => str1 == str2,
            _ => false,
        }
    }
}

/// Internal listener identity for precise once/remove (not exposed to JS).
static NEXT_LISTENER_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
pub struct ListenerOptions<'js> {
    prepend: bool,
    once: bool,
    resist_stop: bool,
    raw: Option<Function<'js>>,
    target_limit: Option<f64>,
}

#[derive(Clone)]
pub struct EventItem<'js> {
    id: u64,
    callback: Function<'js>,
    // Native once entries materialize their wrapper lazily. For a
    // subclass registration the JS wrapper already exists and owns
    // removal, while callback remains the public listener identity.
    raw: Option<Function<'js>>,
    once: bool,
    resist_stop: bool,
    warned: bool,
    /// Shared with emit snapshots so recursive `emit` can mark a once listener
    /// as fired and outer snapshots skip a second call (Node onceWrapper).
    fired: Rc<Cell<bool>>,
}

pub type EventList<'js> = Vec<(EventKey<'js>, Vec<EventItem<'js>>)>;
pub type Events<'js> = Arc<RwLock<EventList<'js>>>;

fn is_remove_listener_key(key: &EventKey<'_>) -> bool {
    matches!(key, EventKey::String(s) if s.as_ref() == "removeListener")
}

fn event_key_to_value<'js>(ctx: &Ctx<'js>, key: &EventKey<'js>) -> Result<Value<'js>> {
    match key {
        EventKey::String(s) => Ok(JsString::from_str(ctx.clone(), s)?.into_value()),
        EventKey::Symbol(sym) => Ok(sym.clone().into_value()),
    }
}

/// Remove one listener by internal ID. Returns true if a listener was removed.
/// When `emit_meta` is true and removal succeeds, emits `removeListener`.
fn remove_listener_by_id<'js, T: Emitter<'js>>(
    ctx: &Ctx<'js>,
    this: &This<Object<'js>>,
    key: &EventKey<'js>,
    id: u64,
    emit_meta: bool,
) -> Result<bool> {
    let events = T::resolve_events_from(ctx, &this.0)?;
    let mut events = events.write().or_throw(ctx)?;
    let Some(index) = events.iter_mut().position(|(k, _)| k == key) else {
        return Ok(false);
    };
    let items = &mut events[index].1;
    let Some(pos) = items.iter().position(|item| item.id == id) else {
        return Ok(false);
    };
    let removed = items.remove(pos);
    let now_empty = items.is_empty();
    if now_empty {
        events.remove(index);
    }
    drop(events);

    if now_empty {
        notify_change::<T>(ctx, &this.0, key, false)?;
    }

    if emit_meta {
        let event_val = event_key_to_value(ctx, key)?;
        T::do_emit(
            to_event(ctx, "removeListener")?,
            This(this.0.clone()),
            ctx,
            Rest(vec![event_val, removed.callback.into_value()]),
            false,
        )?;
    }

    Ok(true)
}

/// Reverse-order remove-all for one event key (Node `removeAllListeners(event)`).
fn remove_all_for_key<'js, T: Emitter<'js>>(
    ctx: &Ctx<'js>,
    this: &This<Object<'js>>,
    key: &EventKey<'js>,
) -> Result<()> {
    let events = T::resolve_events_from(ctx, &this.0)?;
    let events_read = events.read().or_throw(ctx)?;
    let ids: Vec<u64> = events_read
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, items)| items.iter().rev().map(|item| item.id).collect())
        .unwrap_or_default();
    drop(events_read);

    for id in ids {
        // emit_meta per actual removal; missing ID is a no-op (reentrancy).
        let _ = remove_listener_by_id::<T>(ctx, this, key, id, true)?;
    }
    Ok(())
}

/// Get the hidden symbol used to store the event list on JS objects.
fn events_symbol<'js>(ctx: &Ctx<'js>) -> Result<Symbol<'js>> {
    Symbol::new_global(ctx.clone(), "__ee")
}

/// Convert a Class into an Object for use with Emitter methods.
fn class_to_obj<'js, C: JsClass<'js>>(class: Class<'js, C>) -> Result<Object<'js>> {
    Object::from_value(class.into_value())
}

/// Probe for a native class without leaving a pending exception behind.
///
/// `Class::from_object` answers "is this object that class?" through
/// `JS_GetOpaque2`, which *throws* `TypeError: <class> object expected` when
/// the class does not match. The ordinary answer for a plain JS object (every
/// bundled `Readable`/`Writable`/`Duplex`) is "not that class", so the throw is
/// spurious: leaving it pending makes the next unrelated `eval` in the same
/// context fail with it. Drop it here.
fn probe_class<'js, C: JsClass<'js>>(ctx: &Ctx<'js>, obj: &Object<'js>) -> Option<Class<'js, C>> {
    let found = Class::<C>::from_object(obj);
    if found.is_none() && ctx.has_exception() {
        let _ = ctx.catch();
    }
    found
}

// Classes using inherited EventTarget/EventEmitter methods still own their
// native listeners. Register only stateless, lifetime-generic downcasts so a
// borrowed method and a native delivery always operate on the same list.
#[derive(Clone, Copy)]
struct NativeSource {
    name: &'static str,
    listeners: for<'a> fn(&Object<'a>) -> Result<Option<Events<'a>>>,
    changed: for<'a> fn(&Object<'a>, &EventKey<'a>, bool) -> Result<()>,
}
#[derive(Default)]
struct NativeSources(std::cell::RefCell<Vec<NativeSource>>);

// No JS handles are retained across contexts.
unsafe impl<'js> JsLifetime<'js> for NativeSources {
    type Changed<'to> = Self;
}

fn register_source<'js, C: Emitter<'js>>(ctx: &Ctx<'js>) -> Result<()>
where
    for<'a> C::Changed<'a>: Emitter<'a>,
{
    if ctx.userdata::<NativeSources>().is_none() {
        ctx.store_userdata(NativeSources::default())
            .map_err(|_| Exception::throw_message(ctx, "Cannot register native event source"))?;
    }
    let registry = ctx.userdata::<NativeSources>().unwrap();
    let mut sources = registry.0.borrow_mut();
    let name = std::any::type_name::<C>();
    if !sources.iter().any(|s| s.name == name) {
        sources.push(NativeSource {
            name,
            listeners: |object| {
                object
                    .as_class::<C::Changed<'_>>()
                    .map(|native| Ok(native.try_borrow()?.get_event_list()))
                    .transpose()
            },
            changed: |object, key, added| {
                if let Some(this) = object.as_class::<C::Changed<'_>>() {
                    C::Changed::listener_changed(this.clone(), key, added)?;
                }
                Ok(())
            },
        });
    }
    Ok(())
}

/// Notify the native receiver after releasing the listener table lock. A
/// stream may start I/O or call back into JS on its first subscription.
fn notify_change<'js, C: Emitter<'js>>(
    ctx: &Ctx<'js>,
    object: &Object<'js>,
    key: &EventKey<'js>,
    added: bool,
) -> Result<()> {
    if let Some(class) = object.as_class::<C>() {
        return C::listener_changed(class.clone(), key, added);
    }
    if ctx.has_exception() {
        let _ = ctx.catch();
        return Ok(());
    }
    let mut source = None;
    if let Some(registry) = ctx.userdata::<NativeSources>() {
        for entry in registry.0.borrow().iter() {
            if (entry.listeners)(object)?.is_some() {
                source = Some(*entry);
                break;
            }
        }
    }
    if let Some(source) = source {
        (source.changed)(object, key, added)?;
    }
    Ok(())
}

/// Resolve the event list from a JS object. For native Emitter classes,
/// reads from the native struct. For plain JS objects (e.g. stream.js Readable),
/// lazily creates and stores a native EventEmitter as a hidden property.
#[allow(clippy::arc_with_non_send_sync)]
pub fn resolve_events<'js>(ctx: &Ctx<'js>, obj: &Object<'js>) -> Result<Events<'js>> {
    // rquickjs shares one opaque class ID among plain native classes.
    // An exception here means a JS object with no native payload, so avoid
    // repeating the failing opaque lookup for each registered class.
    if let Some(class) = obj.as_class::<EventEmitter>() {
        return Ok(class.try_borrow()?.events.clone());
    } else if ctx.has_exception() {
        let _ = ctx.catch();
    } else if let Some(class) = obj.as_class::<EventTarget>() {
        return Ok(class.try_borrow()?.events.clone());
    } else if let Some(registry) = ctx.userdata::<NativeSources>() {
        for source in registry.0.borrow().iter() {
            if let Some(events) = (source.listeners)(obj)? {
                return Ok(events);
            }
        }
    }
    let sym = events_symbol(ctx)?;
    // Check for hidden property
    if let Some(ee) = obj.get::<_, Option<Class<'js, EventEmitter<'js>>>>(sym.clone())? {
        return Ok(ee.borrow().events.clone());
    }
    // Create and store a new one
    let events: Events<'js> = Arc::new(RwLock::new(Vec::new()));
    let ee = Class::instance(
        ctx.clone(),
        EventEmitter {
            events: events.clone(),
            observers: Vec::new(),
        },
    )?;
    obj.set(sym, ee)?;
    Ok(events)
}

type ListenerObserver = Rc<dyn Fn(&Ctx<'_>, &str, bool)>;

#[rquickjs::class]
#[derive(Clone)]
pub struct EventEmitter<'js> {
    pub events: Events<'js>,
    observers: Vec<ListenerObserver>,
}

impl EventEmitter<'_> {
    /// Share one listener table between native dispatch and the inherited
    /// methods of a JS stream. The class instance owns and traces the callbacks.
    pub fn bind_to<'js>(
        ctx: &Ctx<'js>,
        target: &Object<'js>,
        emitter: Class<'js, EventEmitter<'js>>,
    ) -> Result<()> {
        target.prop(
            events_symbol(ctx)?,
            rquickjs::object::Property::from(emitter),
        )
    }

    /// Notify native consumers of the first and last listener for each name.
    /// Observers must not retain JS values or call back into the emitter.
    pub fn observe_event_names(
        &mut self,
        ctx: &Ctx<'_>,
        observer: impl Fn(&Ctx<'_>, &str, bool) + 'static,
    ) {
        for (key, _) in self.events.read().unwrap().iter() {
            if let EventKey::String(name) = key {
                observer(ctx, name, true);
            }
        }
        self.observers.push(Rc::new(observer));
    }
}

unsafe impl<'js> JsLifetime<'js> for EventEmitter<'js> {
    type Changed<'to> = EventEmitter<'to>;
}

impl<'js> Emitter<'js> for EventEmitter<'js> {
    fn get_event_list(&self) -> Arc<RwLock<EventList<'js>>> {
        self.events.clone()
    }

    fn on_event_changed_in(
        &mut self,
        ctx: &Ctx<'js>,
        event: EventKey<'js>,
        added: bool,
    ) -> Result<()> {
        if let EventKey::String(name) = event {
            for observer in &self.observers {
                observer(ctx, &name, added);
            }
        }
        Ok(())
    }
}

impl<'js> Trace<'js> for EventEmitter<'js> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        self.trace_event_emitter(tracer);
    }
}

#[rquickjs::methods]
impl<'js> EventEmitter<'js> {
    #[qjs(constructor)]
    pub fn new() -> Self {
        Self {
            #[allow(clippy::arc_with_non_send_sync)]
            events: Arc::new(RwLock::new(Vec::new())),
            observers: Vec::new(),
        }
    }
}

pub trait EmitError<'js> {
    fn emit_error<C>(self, id: &'static str, ctx: &Ctx<'js>, this: Class<'js, C>) -> Result<bool>
    where
        C: Emitter<'js>;
}

impl<'js, T> EmitError<'js> for Result<T> {
    fn emit_error<C>(self, id: &'static str, ctx: &Ctx<'js>, this: Class<'js, C>) -> Result<bool>
    where
        C: Emitter<'js>,
    {
        if let Err(err) = self.catch(ctx) {
            trace!("Error caught in: {}", id);
            // A native backend dispatching through its JS owner keeps no
            // listeners of its own, so its table is always empty: ask the owner
            // instead. Every other class keeps using its own listener table.
            let handled = match this.borrow().js_owner(ctx) {
                Some(owner) => {
                    owner
                        .get::<_, Value>("listenerCount")
                        .ok()
                        .and_then(|v| v.as_function().cloned())
                        .and_then(|f| f.call::<_, i64>((This(owner), "error")).ok())
                        .unwrap_or(0)
                        > 0
                },
                None => this.borrow().has_listener_str("error"),
            };
            if handled {
                let error_value = err.into_value(ctx)?;
                C::emit_str(this, ctx, "error", vec![error_value], false)?;
                return Ok(true);
            }
            return Err(err.throw(ctx));
        }
        Ok(false)
    }
}

pub trait Emitter<'js>
where
    Self: JsClass<'js> + Sized + 'js,
{
    fn get_event_list(&self) -> Arc<RwLock<EventList<'js>>>;

    /// The JS stream object that owns this native handle, if any.
    ///
    /// When a native class is only a backend (`net.Socket` is a JS `Duplex`
    /// whose `_handle` is this object) events must be dispatched on the owner,
    /// not on the bare handle.
    fn js_owner(&self, _ctx: &Ctx<'js>) -> Option<Object<'js>> {
        None
    }

    /// Whether events are dispatched on the JS object instead of the Rust
    /// `EventList`. Native stream backends return true so there is a single
    /// listener table (the JS one).
    fn emits_through_js() -> bool {
        false
    }

    fn on_event_changed_in(
        &mut self,
        _ctx: &Ctx<'js>,
        event: EventKey<'js>,
        added: bool,
    ) -> Result<()> {
        self.on_event_changed(event, added)
    }

    fn listener_changed(this: Class<'js, Self>, key: &EventKey<'js>, added: bool) -> Result<()> {
        this.try_borrow_mut()?
            .on_event_changed_in(this.ctx(), key.clone(), added)
    }

    fn on_event_changed(&mut self, _event: EventKey<'js>, _added: bool) -> Result<()> {
        Ok(())
    }

    /// Resolve the event list from a `this` object. For native classes,
    /// extracts from the class data. For plain JS objects, uses the hidden property.
    fn resolve_events_from(ctx: &Ctx<'js>, this: &Object<'js>) -> Result<Events<'js>> {
        if let Some(class) = probe_class::<Self>(ctx, this) {
            return Ok(class.borrow().get_event_list());
        }
        resolve_events(ctx, this)
    }

    /// Share the parent prototype and use the actual receiver's listener table.
    fn inherit_event_target(ctx: &Ctx<'js>, ctor: &Object<'js>) -> Result<Object<'js>>
    where
        for<'a> Self::Changed<'a>: Emitter<'a>,
    {
        init(ctx)?;
        register_source::<Self>(ctx)?;
        let parent: Object = ctx.globals().get("EventTarget")?;
        let proto = Class::<Self>::prototype(ctx)?.or_throw_msg(ctx, "Missing native prototype")?;
        proto.set_prototype(Some(&parent.get("prototype")?))?;
        ctor.set_prototype(Some(&parent))?;
        Ok(proto)
    }

    fn inherit_event_emitter(ctx: &Ctx<'js>) -> Result<Object<'js>>
    where
        for<'a> Self::Changed<'a>: Emitter<'a>,
    {
        register_source::<Self>(ctx)?;
        let parent = Class::<EventEmitter>::prototype(ctx)?
            .or_throw_msg(ctx, "Missing EventEmitter prototype")?;
        if !parent.contains_key("on")? {
            EventEmitter::add_event_emitter_prototype(ctx)?;
        }
        let proto = Class::<Self>::prototype(ctx)?.or_throw_msg(ctx, "Missing native prototype")?;
        proto.set_prototype(Some(&parent))?;
        Ok(proto)
    }

    fn add_event_emitter_prototype(ctx: &Ctx<'js>) -> Result<Object<'js>> {
        let proto = Class::<Self>::prototype(ctx)?
            .or_throw_msg(ctx, "Prototype for EventEmitter not found")?;

        let on = Function::new(ctx.clone(), Self::on)?;
        let off = Function::new(ctx.clone(), Self::remove_event_listener)?;

        proto.set("once", Func::from(Self::once))?;
        proto.set("on", on.clone())?;
        proto.set("emit", Func::from(Self::emit))?;
        proto.set("prependListener", Func::from(Self::prepend_listener))?;
        proto.set(
            "prependOnceListener",
            Func::from(Self::prepend_once_listener),
        )?;
        proto.set("off", off.clone())?;
        proto.set("eventNames", Func::from(Self::event_names))?;
        proto.set("addListener", on)?;
        proto.set("removeListener", off)?;
        proto.set("listenerCount", Func::from(Self::listener_count))?;
        proto.set("listeners", Func::from(Self::listeners))?;
        proto.set("rawListeners", Func::from(Self::raw_listeners))?;
        proto.set("setMaxListeners", Func::from(Self::set_max_listeners))?;
        proto.set("getMaxListeners", Func::from(Self::get_max_listeners))?;
        proto.set("removeAllListeners", Func::from(Self::remove_all_listeners))?;
        for name in [
            "addListener",
            "removeListener",
            "once",
            "emit",
            "eventNames",
            "prependListener",
            "prependOnceListener",
            "listenerCount",
            "listeners",
            "rawListeners",
            "setMaxListeners",
            "getMaxListeners",
            "removeAllListeners",
        ] {
            proto.get::<_, Function>(name)?.set_name(name)?;
        }
        Ok(proto)
    }

    fn add_event_target_prototype(ctx: &Ctx<'js>) -> Result<Object<'js>> {
        let proto = Class::<Self>::prototype(ctx)?
            .or_throw_msg(ctx, "Prototype for EventTarget not found")?;

        let on = Function::new(ctx.clone(), Self::evt_add_event_listener)?;
        let off = Function::new(ctx.clone(), Self::remove_event_listener)?;

        let listeners = Function::new(ctx.clone(), Self::listeners)?;
        let install: Function = ctx.eval(include_str!("event_target.js"))?;
        install.call::<_, ()>((proto.clone(), on, off, listeners))?;
        proto.set("dispatchEvent", Func::from(Self::evt_dispatch_event))?;

        Ok(proto)
    }

    fn trace_event_emitter<'a>(&self, tracer: Tracer<'a, 'js>) {
        let events = self.get_event_list();
        let events = events.read().unwrap();
        for (key, items) in events.iter() {
            if let EventKey::Symbol(sym) = &key {
                tracer.mark(sym);
            }

            for item in items {
                tracer.mark(&item.callback);
                if let Some(raw) = &item.raw {
                    tracer.mark(raw);
                }
            }
        }
    }

    fn remove_event_listener_str(
        this: Class<'js, Self>,
        ctx: &Ctx<'js>,
        event: &str,
        listener: Function<'js>,
    ) -> Result<Object<'js>> {
        let event = to_event(ctx, event)?;
        Self::remove_event_listener(
            This(class_to_obj(this)?),
            ctx.clone(),
            event,
            Opt(Some(listener.into_value())),
        )
    }

    fn remove_event_listener(
        this: This<Object<'js>>,
        ctx: Ctx<'js>,
        event: Value<'js>,
        listener: Opt<Value<'js>>,
    ) -> Result<Object<'js>> {
        let listener = Self::checked_listener(&ctx, listener)?;
        let key = EventKey::from_value(&ctx, event.clone())?;
        let events = Self::resolve_events_from(&ctx, &this)?;
        let mut events = events.write().or_throw(&ctx)?;
        let mut removed_last = false;
        let mut removed_cb: Option<Function<'js>> = None;
        if let Some(index) = events.iter_mut().position(|(k, _)| k == &key) {
            let items = &mut events[index].1;
            // Node removes the *most recently* registered matching listener.
            if let Some(pos) = items
                .iter()
                .rposition(|item| item.callback == listener || item.raw.as_ref() == Some(&listener))
            {
                removed_cb = Some(items.remove(pos).callback);
                if items.is_empty() {
                    events.remove(index);
                    removed_last = true;
                }
            }
        };
        drop(events);

        if removed_last {
            notify_change::<Self>(&ctx, &this.0, &key, false)?;
        }

        // Node: emit "removeListener" after removal, without holding the list lock.
        if let Some(removed) = removed_cb {
            Self::do_emit(
                to_event(&ctx, "removeListener")?,
                This(this.0.clone()),
                &ctx,
                Rest(vec![event, removed.into_value()]),
                false,
            )?;
        }

        Ok(this.0)
    }

    fn add_event_listener_str(
        this: Class<'js, Self>,
        ctx: &Ctx<'js>,
        event: &str,
        listener: Function<'js>,
        prepend: bool,
        once: bool,
    ) -> Result<Object<'js>> {
        let event = to_event(ctx, event)?;
        Self::add_event_listener(
            This(class_to_obj(this)?),
            ctx.clone(),
            event,
            listener,
            prepend,
            once,
        )
    }

    fn checked_listener(ctx: &Ctx<'js>, value: Opt<Value<'js>>) -> Result<Function<'js>> {
        value
            .0
            .as_ref()
            .and_then(|v| v.as_function().cloned())
            .ok_or_else(|| {
                lexe_utils::error::invalid_arg(ctx, "listener", "function", value.0.as_ref())
            })
    }

    fn once(
        this: This<Object<'js>>,
        ctx: Ctx<'js>,
        event: Value<'js>,
        listener: Opt<Value<'js>>,
    ) -> Result<Object<'js>> {
        let listener = Self::checked_listener(&ctx, listener)?;
        Self::add_event_listener(this, ctx, event, listener, false, true)
    }

    fn on(
        this: This<Object<'js>>,
        ctx: Ctx<'js>,
        event: Value<'js>,
        listener: Opt<Value<'js>>,
    ) -> Result<Object<'js>> {
        let listener = Self::checked_listener(&ctx, listener)?;
        Self::add_event_listener(this, ctx, event, listener, false, false)
    }

    fn prepend_listener(
        this: This<Object<'js>>,
        ctx: Ctx<'js>,
        event: Value<'js>,
        listener: Opt<Value<'js>>,
    ) -> Result<Object<'js>> {
        let listener = Self::checked_listener(&ctx, listener)?;
        Self::add_event_listener(this, ctx, event, listener, true, false)
    }

    fn prepend_once_listener(
        this: This<Object<'js>>,
        ctx: Ctx<'js>,
        event: Value<'js>,
        listener: Opt<Value<'js>>,
    ) -> Result<Object<'js>> {
        let listener = Self::checked_listener(&ctx, listener)?;
        Self::add_event_listener(this, ctx, event, listener, true, true)
    }

    fn evt_add_event_listener(
        this: This<Object<'js>>,
        ctx: Ctx<'js>,
        event: Value<'js>,
        listener: Function<'js>,
        options: Opt<Object<'js>>,
    ) -> Result<Object<'js>> {
        let (once, resist_stop, target_limit) = if let Some(options) = options.0 {
            let marker = Symbol::new_global(ctx.clone(), "lexe.event.resistStop")?;
            (
                options.get::<_, Option<bool>>("once")?.unwrap_or(false),
                options.get::<_, Option<bool>>(marker)?.unwrap_or(false),
                options.get::<_, Value>("limit")?.as_number(),
            )
        } else {
            (false, false, None)
        };
        Self::add_listener_inner(
            this,
            ctx,
            event,
            listener,
            ListenerOptions {
                once,
                resist_stop,
                target_limit,
                ..Default::default()
            },
        )
    }

    fn add_event_listener(
        this: This<Object<'js>>,
        ctx: Ctx<'js>,
        event: Value<'js>,
        listener: Function<'js>,
        prepend: bool,
        once: bool,
    ) -> Result<Object<'js>> {
        Self::add_listener_inner(
            this,
            ctx,
            event,
            listener,
            ListenerOptions {
                prepend,
                once,
                ..Default::default()
            },
        )
    }

    fn add_listener_inner(
        this: This<Object<'js>>,
        ctx: Ctx<'js>,
        event: Value<'js>,
        listener: Function<'js>,
        options: ListenerOptions<'js>,
    ) -> Result<Object<'js>> {
        let ListenerOptions {
            prepend,
            once,
            resist_stop,
            raw,
            target_limit,
        } = options;
        // Node emits "newListener" *before* inserting, without holding the list lock.
        // Always emit, including when event is "newListener" or "removeListener"
        // (emit-before-insert avoids infinite recursion on the same registration).
        // Propagate listener exceptions (do not swallow).
        Self::do_emit(
            to_event(&ctx, "newListener")?,
            This(this.0.clone()),
            &ctx,
            Rest(vec![event.clone(), listener.clone().into_value()]),
            false,
        )?;

        // Converting keys and reading user-visible properties can re-enter
        // the emitter. Never do either with the listener table locked.
        let key = EventKey::from_value(&ctx, event)?;
        let max = match target_limit {
            Some(limit) => limit,
            None => Self::get_max_listeners(This(this.0.clone()), ctx.clone())?,
        };
        let events = Self::resolve_events_from(&ctx, &this)?;
        let mut events = events.write().or_throw(&ctx)?;
        let mut is_new = false;

        let items = match events.iter_mut().find(|(k, _)| k == &key) {
            Some((_, entry_items)) => entry_items,
            None => {
                is_new = true;
                events.push((key.clone(), Vec::new()));
                &mut events.last_mut().unwrap().1
            },
        };

        let warned = items.len() > 1 && items[0].warned;
        let item = EventItem {
            raw,
            warned,
            id: NEXT_LISTENER_ID.fetch_add(1, Ordering::Relaxed),
            callback: listener,
            once,
            resist_stop,
            fired: Rc::new(Cell::new(false)),
        };
        if !prepend {
            items.push(item);
        } else {
            items.insert(0, item);
        }
        let count = items.len();
        let warn = !warned && count > 1 && max > 0.0 && count as f64 > max;
        if warn {
            for item in items {
                item.warned = true;
            }
        }
        drop(events);
        if warn {
            let send: Function = ctx.eval(r#"(function (emitter, type, count, max) {
                const proc = globalThis[Symbol.for("lexe.process")];
                if (!proc?.emitWarning) return;
                const name = emitter.constructor?.name || "EventEmitter";
                const warning = new Error("Possible EventEmitter memory leak detected. " +
                    count + " " + String(type) + " listeners added to [" + name +
                    "]. MaxListeners is " + max + ". Use emitter.setMaxListeners() to increase limit");
                proc.emitWarning(Object.assign(warning, {
                    name: "MaxListenersExceededWarning", emitter, type, count,
                }));
            })"#)?;
            send.call::<_, ()>((this.0.clone(), event_key_to_value(&ctx, &key)?, count, max))?;
        }
        if is_new {
            notify_change::<Self>(&ctx, &this.0, &key, true)?;
        }
        Ok(this.0)
    }

    fn has_listener_str(&self, event: &str) -> bool {
        let key = EventKey::String(event.into());
        has_key(self.get_event_list(), key)
    }

    #[allow(dead_code)]
    fn has_listener(&self, ctx: Ctx<'js>, event: Value<'js>) -> Result<bool> {
        let key = EventKey::from_value(&ctx, event)?;
        Ok(has_key(self.get_event_list(), key))
    }

    #[allow(dead_code)]
    fn get_listeners(&self, ctx: &Ctx<'js>, event: Value<'js>) -> Result<Vec<Function<'js>>> {
        let key = EventKey::from_value(ctx, event)?;
        Ok(find_all_listeners(self.get_event_list(), key))
    }

    fn get_listeners_str(&self, event: &str) -> Vec<Function<'js>> {
        let key = EventKey::String(event.into());
        find_all_listeners(self.get_event_list(), key)
    }

    fn do_emit(
        event: Value<'js>,
        this: This<Object<'js>>,
        ctx: &Ctx<'js>,
        args: Rest<Value<'js>>,
        defer: bool,
    ) -> Result<bool> {
        Self::do_emit_inner(event, this, ctx, args, defer, false)
    }

    fn do_emit_inner(
        event: Value<'js>,
        this: This<Object<'js>>,
        ctx: &Ctx<'js>,
        args: Rest<Value<'js>>,
        defer: bool,
        dom_dispatch: bool,
    ) -> Result<bool> {
        let events = Self::resolve_events_from(ctx, &this)?;
        let key = EventKey::from_value(ctx, event.clone())?;
        let is_error_event =
            !dom_dispatch && matches!(&key, EventKey::String(s) if s.as_ref() == "error");

        // Node invokes `errorMonitor` listeners before handling/throwing an `"error"` event.
        if is_error_event {
            let monitor_sym: Value<'js> = ctx.eval("Symbol.for('events.errorMonitor')")?;
            let monitor_key = EventKey::from_value(ctx, monitor_sym)?;
            let monitor_cbs: Vec<(u64, Function<'js>, bool, Rc<Cell<bool>>)> = {
                let events_read = events.read().or_throw(ctx)?;
                events_read
                    .iter()
                    .find(|(k, _)| k == &monitor_key)
                    .map(|(_, items)| {
                        items
                            .iter()
                            .map(|item| {
                                (
                                    item.id,
                                    match (&item.raw, item.once) {
                                        (Some(wrapper), false) => wrapper.clone(),
                                        _ => item.callback.clone(),
                                    },
                                    item.once,
                                    Rc::clone(&item.fired),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };
            for (id, callback, was_once, fired) in monitor_cbs {
                if was_once {
                    if fired.get() {
                        continue;
                    }
                    let _ = remove_listener_by_id::<Self>(ctx, &this, &monitor_key, id, true)?;
                    fired.set(true);
                }
                let call_args: Vec<Value<'js>> = args.iter().map(|arg| arg.to_owned()).collect();
                let this_val = This(this.0.clone().into_value());
                if defer {
                    lexe_utils::ctx::defer_call(&callback, (this_val, Rest(call_args)))?;
                } else {
                    let ret: Value<'js> = callback.call((this_val, Rest(call_args)))?;
                    if !dom_dispatch {
                        attach_capture_rejection(ctx, &this.0, ret, &event, &args.0)?;
                    } else if let Some(ev_obj) = args.0.first().and_then(|v| v.as_object()) {
                        let stop_imm_sym =
                            Symbol::new_global(ctx.clone(), "lexe.event.stopImmediate")?;
                        if ev_obj.get::<_, Option<bool>>(stop_imm_sym)? == Some(true) {
                            break;
                        }
                    }
                }
            }
        }

        let events_read = events.read().or_throw(ctx)?;
        if let Some(index) = events_read.iter().position(|(k, _)| k == &key) {
            // Snapshot by ID + shared fired flag (Node onceWrapper semantics).
            let items = &events_read[index].1;
            let callbacks = items.clone();
            drop(events_read);

            let mut stopped = false;
            for EventItem {
                id,
                callback,
                raw,
                once: was_once,
                fired,
                resist_stop,
                ..
            } in callbacks
            {
                if stopped && !resist_stop {
                    continue;
                }
                if was_once {
                    // Already consumed by a recursive emit — skip (Node fired).
                    if fired.get() {
                        continue;
                    }
                    // Node: removeListener, then fired=true, then call listener.
                    let _ = remove_listener_by_id::<Self>(ctx, &this, &key, id, true)?;
                    fired.set(true);
                }
                let callback = if was_once {
                    callback
                } else {
                    raw.unwrap_or(callback)
                };
                let call_args: Vec<Value<'js>> = args.iter().map(|arg| arg.to_owned()).collect();
                let this_val = This(this.0.clone().into_value());
                if defer {
                    lexe_utils::ctx::defer_call(&callback, (this_val, Rest(call_args)))?;
                } else {
                    let ret: Value<'js> = callback.call((this_val, Rest(call_args)))?;
                    if !dom_dispatch {
                        attach_capture_rejection(ctx, &this.0, ret, &event, &args.0)?;
                    } else if let Some(ev_obj) = args.0.first().and_then(|v| v.as_object()) {
                        let stop_imm_sym =
                            Symbol::new_global(ctx.clone(), "lexe.event.stopImmediate")?;
                        if ev_obj.get::<_, Option<bool>>(stop_imm_sym)? == Some(true) {
                            stopped = true;
                        }
                    }
                }
            }
            Ok(true)
        } else {
            drop(events_read);
            if is_error_event {
                return Err(throw_unhandled_error(ctx, &this.0, &args.0));
            }
            Ok(false)
        }
    }

    fn emit_str(
        this: Class<'js, Self>,
        ctx: &Ctx<'js>,
        event: &str,
        args: Vec<Value<'js>>,
        defer: bool,
    ) -> Result<()> {
        if Self::emits_through_js() {
            let base = class_to_obj(this.clone())?;
            let owner =
                probe_class::<Self>(ctx, &base).and_then(|class| class.borrow().js_owner(ctx));
            let (target, emit) = if let Some(owner) = owner {
                let dispatch: Value = owner.get("_onSocketEvent")?;
                let emit = if dispatch.is_function() {
                    dispatch
                } else {
                    owner.get("emit")?
                };
                (owner, emit)
            } else {
                let emit: Value = base.get("emit")?;
                (base, emit)
            };
            if let Some(emit) = emit.as_function() {
                let mut call_args = Args::new(ctx.clone(), args.len() + 1);
                call_args.this(target)?;
                call_args.push_arg(event)?;
                for arg in args {
                    call_args.push_arg(arg)?;
                }
                if defer {
                    emit.defer_arg(call_args)?;
                } else {
                    emit.call_arg::<Value>(call_args)?;
                }
                return Ok(());
            }
        }
        let event = to_event(ctx, event)?;
        Self::do_emit(event, This(class_to_obj(this)?), ctx, args.into(), defer)?;
        Ok(())
    }

    fn emit(
        this: This<Object<'js>>,
        ctx: Ctx<'js>,
        event: Value<'js>,
        args: Rest<Value<'js>>,
    ) -> Result<bool> {
        Self::do_emit(event, this, &ctx, args, false)
    }

    fn evt_dispatch_event(
        this: This<Object<'js>>,
        ctx: Ctx<'js>,
        event: Value<'js>,
    ) -> Result<bool> {
        let Some(event_obj) = event.as_object() else {
            return Err(Exception::throw_type(
                &ctx,
                "Failed to execute 'dispatchEvent' on 'EventTarget': parameter 1 is not of type 'Event'.",
            ));
        };
        let Some(event_type) = event.get_optional::<_, Value<'js>>("type")? else {
            return Err(Exception::throw_type(
                &ctx,
                "Failed to execute 'dispatchEvent' on 'EventTarget': parameter 1 is not of type 'Event'.",
            ));
        };
        let target_sym = Symbol::new_global(ctx.clone(), "lexe.event.target")?;
        let current_target_sym = Symbol::new_global(ctx.clone(), "lexe.event.currentTarget")?;
        let phase_sym = Symbol::new_global(ctx.clone(), "lexe.event.eventPhase")?;
        let stop_imm_sym = Symbol::new_global(ctx.clone(), "lexe.event.stopImmediate")?;
        let stopped_sym = Symbol::new_global(ctx.clone(), "lexe.event.stopped")?;
        let default_prevented_sym = Symbol::new_global(ctx.clone(), "lexe.event.defaultPrevented")?;

        if event_obj.get_optional::<_, i32>(phase_sym.clone())? == Some(2) {
            let name = event_type
                .as_string()
                .and_then(|s| s.to_string().ok())
                .unwrap_or_default();
            return Err(lexe_utils::error::with_code(
                &ctx,
                Exception::throw_message(
                    &ctx,
                    &format!("The event \"{name}\" is already being dispatched"),
                ),
                "ERR_EVENT_RECURSION",
            ));
        }
        let _ = event_obj.set(target_sym, this.0.clone());
        let _ = event_obj.set(current_target_sym.clone(), this.0.clone());
        let _ = event_obj.set(phase_sym.clone(), 2i32);
        let _ = event_obj.set(stop_imm_sym.clone(), false);
        let _ = event_obj.set(stopped_sym, false);
        // Preserve plain non-Event mock object support in tests.
        let is_native_event = probe_class::<Event>(&ctx, event_obj).is_some()
            || probe_class::<CustomEvent>(&ctx, event_obj).is_some()
            || probe_class::<ErrorEvent>(&ctx, event_obj).is_some()
            || probe_class::<CloseEvent>(&ctx, event_obj).is_some()
            || probe_class::<MessageEvent>(&ctx, event_obj).is_some()
            || probe_class::<ProgressEvent>(&ctx, event_obj).is_some();
        if !is_native_event {
            let _ = event_obj.set("target", this.0.clone());
            let _ = event_obj.set("currentTarget", this.0.clone());
        }

        let res = Self::do_emit_inner(
            event_type,
            this,
            &ctx,
            Rest(vec![event.clone()]),
            false,
            true,
        );

        let _ = event_obj.set(current_target_sym, rquickjs::Null);
        let _ = event_obj.set(phase_sym, 0i32);
        let _ = event_obj.set(stop_imm_sym, false);
        if !is_native_event {
            let _ = event_obj.set("currentTarget", rquickjs::Null);
        }
        res?;
        let default_prevented = event_obj
            .get_optional::<_, bool>(default_prevented_sym)?
            .or(event_obj.get_optional::<_, bool>("defaultPrevented")?)
            .unwrap_or(false);
        Ok(!default_prevented)
    }

    fn event_names(this: This<Object<'js>>, ctx: Ctx<'js>) -> Result<Vec<Value<'js>>> {
        let events = Self::resolve_events_from(&ctx, &this)?;
        let events = events.read().or_throw(&ctx)?;

        let mut names = Vec::with_capacity(events.len());
        for (key, _entry) in events.iter() {
            let value = match key {
                EventKey::Symbol(symbol) => symbol.clone().into_value(),
                EventKey::String(str) => JsString::from_str(ctx.clone(), str)?.into(),
            };

            names.push(value)
        }

        Ok(names)
    }

    fn listener_count(
        this: This<Object<'js>>,
        ctx: Ctx<'js>,
        event: Value<'js>,
        listener: Opt<Function<'js>>,
    ) -> Result<usize> {
        let events = Self::resolve_events_from(&ctx, &this)?;
        let key = EventKey::from_value(&ctx, event)?;
        let events = events.read().or_throw(&ctx)?;
        Ok(events
            .iter()
            .find(|(k, _)| k == &key)
            .map_or(0, |(_, items)| match listener.0 {
                Some(listener) => items
                    .iter()
                    .filter(|item| {
                        item.callback == listener || item.raw.as_ref() == Some(&listener)
                    })
                    .count(),
                None => items.len(),
            }))
    }

    /// Returns a copy of the array of listeners for the event named `event`.
    fn listeners(
        this: This<Object<'js>>,
        ctx: Ctx<'js>,
        event: Opt<Value<'js>>,
    ) -> Result<Vec<Function<'js>>> {
        let events = Self::resolve_events_from(&ctx, &this)?;
        let key = EventKey::from_value(
            &ctx,
            event.0.unwrap_or_else(|| Value::new_undefined(ctx.clone())),
        )?;
        Ok(find_all_listeners(events, key))
    }

    /// Lazily materialize a stable callable wrapper for each once entry.
    /// It shares the fired bit with native dispatch and re-entrant snapshots.
    fn raw_listeners(
        this: This<Object<'js>>,
        ctx: Ctx<'js>,
        event: Opt<Value<'js>>,
    ) -> Result<Vec<Function<'js>>> {
        let event = event.0.unwrap_or_else(|| Value::new_undefined(ctx.clone()));
        let key = EventKey::from_value(&ctx, event.clone())?;
        let events = Self::resolve_events_from(&ctx, &this)?;
        let snapshot = {
            let list = events.read().or_throw(&ctx)?;
            let Some((_, items)) = list.iter().find(|(k, _)| k == &key) else {
                return Ok(vec![]);
            };
            items.clone()
        };
        let mut raw = Vec::with_capacity(snapshot.len());
        for item in snapshot {
            if let Some(wrapper) = item.raw {
                raw.push(wrapper);
            } else if !item.once {
                raw.push(item.callback);
            } else {
                let fired = item.fired;
                let claim = Func::from(move || !fired.replace(true));
                let factory: Function = ctx.eval(
                    r#"((emitter, event, listener, claim) => {
                  function onceWrapper(...args) {
                    if (!claim()) return;
                    emitter.removeListener(event, onceWrapper);
                    return Reflect.apply(listener, emitter, args);
                  }
                  onceWrapper.listener = listener;
                  return onceWrapper;
                })"#,
                )?;
                let wrapper: Function =
                    factory.call((this.0.clone(), event.clone(), item.callback, claim))?;
                let mut list = events.write().or_throw(&ctx)?;
                if let Some(entry) = list
                    .iter_mut()
                    .find(|(k, _)| k == &key)
                    .and_then(|(_, items)| items.iter_mut().find(|v| v.id == item.id))
                {
                    entry.raw = Some(wrapper.clone());
                }
                raw.push(wrapper);
            }
        }
        Ok(raw)
    }

    fn set_max_listeners(
        this: This<Object<'js>>,
        ctx: Ctx<'js>,
        n: Opt<Value<'js>>,
    ) -> Result<Object<'js>> {
        let Some(value) = n.0.as_ref().and_then(|v| v.as_number()) else {
            return Err(lexe_utils::error::invalid_arg(
                &ctx,
                "n",
                "number",
                n.0.as_ref(),
            ));
        };
        if value.is_nan() || value < 0.0 {
            return Err(lexe_utils::error::out_of_range(&ctx,
                &format!("The value of \"n\" is out of range. It must be a non-negative number. Received {value}")));
        }
        this.set("_maxListeners", value)?;
        Ok(this.0)
    }

    /// `getMaxListeners()` — the per-instance value, else `EventEmitter.defaultMaxListeners`.
    fn get_max_listeners(this: This<Object<'js>>, ctx: Ctx<'js>) -> Result<f64> {
        let stored: Value = this.get("_maxListeners")?;
        if let Some(n) = stored.as_number() {
            return Ok(n);
        }
        // Fall back to the constructor's `defaultMaxListeners` (10 unless the
        // application changed it).
        let ctor: Value = ctx.globals().get("__lexeEventEmitterCtor")?;
        if let Some(ctor) = ctor.as_object() {
            let default: Value = ctor.get("defaultMaxListeners")?;
            if let Some(n) = default.as_number() {
                return Ok(n);
            }
        }
        Ok(10.0)
    }

    fn remove_all_listeners(
        this: This<Object<'js>>,
        ctx: Ctx<'js>,
        event: Opt<Value<'js>>,
    ) -> Result<Object<'js>> {
        match event.0 {
            Some(event_val) if !event_val.is_undefined() => {
                let key = EventKey::from_value(&ctx, event_val)?;
                remove_all_for_key::<Self>(&ctx, &this, &key)?;
            },
            _ => {
                // Snapshot current event names; process non-removeListener first,
                // then removeListener itself (Node order).
                let events = Self::resolve_events_from(&ctx, &this)?;
                let events = events.read().or_throw(&ctx)?;
                let keys: Vec<EventKey<'js>> = events
                    .iter()
                    .filter(|(_, items)| !items.is_empty())
                    .map(|(k, _)| k.clone())
                    .collect();
                drop(events);

                for key in keys.iter().filter(|k| !is_remove_listener_key(k)) {
                    remove_all_for_key::<Self>(&ctx, &this, key)?;
                }
                remove_all_for_key::<Self>(
                    &ctx,
                    &this,
                    &EventKey::String("removeListener".into()),
                )?;
            },
        }

        Ok(this.0)
    }
}

fn find_all_listeners<'js>(
    events: Arc<RwLock<EventList<'js>>>,
    key: EventKey<'js>,
) -> Vec<Function<'js>> {
    let events = events.read().unwrap();
    let items = events.iter().find(|(k, _)| k == &key);
    if let Some((_, callbacks)) = items {
        callbacks.iter().map(|item| item.callback.clone()).collect()
    } else {
        vec![]
    }
}

fn has_key<'js>(event_list: Arc<RwLock<EventList<'js>>>, key: EventKey<'js>) -> bool {
    event_list.read().unwrap().iter().any(|(k, _)| k == &key)
}

fn is_capture_rejections_enabled<'js>(ctx: &Ctx<'js>, this: &Object<'js>) -> Result<bool> {
    let capture_sym = Symbol::new_global(ctx.clone(), "kCapture")?;
    let inst_val: Value<'js> = this.get(capture_sym)?;
    if let Some(b) = inst_val.as_bool() {
        return Ok(b);
    }
    let ctor: Value<'js> = ctx.globals().get("__lexeEventEmitterCtor")?;
    if let Some(ctor_obj) = ctor.as_object() {
        if let Some(b) = ctor_obj
            .get::<_, Value<'js>>("captureRejections")?
            .as_bool()
        {
            return Ok(b);
        }
    }
    Ok(false)
}

fn throw_unhandled_error<'js>(
    ctx: &Ctx<'js>,
    emitter: &Object<'js>,
    args: &[Value<'js>],
) -> rquickjs::Error {
    let make_err: Result<Value<'js>> = (|| {
        let helper: Function<'js> = ctx.eval(
            r#"(function (hasArg, er) {
  if (er instanceof Error) {
    // Preserve error identity and leave caught stacks alone. The fatal
    // diagnostic also needs the emission site, which may be in a later tick.
    try {
      const ctor = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(this), "constructor")?.value;
      const name = typeof ctor === "function" && ctor.name;
      const where = name ? " on " + name + " instance" : "";
      const stack = new Error().stack;
      Object.defineProperty(er, Symbol.for("lexe.unhandledErrorEvent"), {
        configurable: true,
        value: "\nEmitted 'error' event" + where + " at:\n" + (typeof stack === "string" ? stack.split("\n").slice(2).join("\n") : "")
      });
    } catch {}
    return er;
  }
  let err;
  if (hasArg) {
    let stringified;
    try {
      stringified = require("node:util").inspect(er);
    } catch (_) {
      try {
        stringified = String(er);
      } catch {
        stringified = typeof er;
      }
    }
    err = new Error("Unhandled error. (" + stringified + ")");
    err.context = er;
  } else {
    err = new Error("Unhandled error. (undefined)");
  }
  err.code = "ERR_UNHANDLED_ERROR";
  return err;
})"#,
        )?;
        match args.first() {
            Some(arg) => helper.call((This(emitter.clone()), true, arg.clone())),
            None => helper.call((false, rquickjs::Undefined)),
        }
    })();

    match make_err {
        Ok(err_val) => ctx.throw(err_val),
        Err(e) => e,
    }
}

fn attach_capture_rejection<'js>(
    ctx: &Ctx<'js>,
    this: &Object<'js>,
    ret: Value<'js>,
    event: &Value<'js>,
    args: &[Value<'js>],
) -> Result<()> {
    if !ret.is_object() || !is_capture_rejections_enabled(ctx, this)? {
        return Ok(());
    }
    let handler: Function = ctx.eval(
        r#"(function (emitter, ret, event, args) {
      try {
        const then = ret.then;
        if (typeof then !== "function") return;
        Reflect.apply(then, ret, [undefined, (error) => {
          const schedule = globalThis[Symbol.for("lexe.process")]?.nextTick ?? queueMicrotask;
          schedule(() => {
            const custom = emitter[Symbol.for("nodejs.rejection")];
            if (typeof custom === "function") {
              // The rejection of a custom handler is independent of the
              // original promise. Let normal unhandledRejection policy run.
              Reflect.apply(custom, emitter, [error, event, ...args]);
              return;
            }
            const key = Symbol.for("kCapture");
            const saved = emitter[key];
            emitter[key] = false;
            try { emitter.emit("error", error); }
            finally {
              if (saved === undefined) delete emitter[key];
              else emitter[key] = saved;
            }
          });
        }]);
      } catch (error) {
        emitter.emit("error", error);
      }
    })"#,
    )?;
    handler.call::<_, ()>((this.clone(), ret, event.clone(), args.to_vec()))?;
    Ok(())
}

fn to_event<'js>(ctx: &Ctx<'js>, event: &str) -> Result<Value<'js>> {
    let event = JsString::from_str(ctx.clone(), event)?;
    Ok(event.into_value())
}

pub struct EventsModule;

impl ModuleDef for EventsModule {
    fn declare(declare: &Declarations) -> Result<()> {
        declare.declare(stringify!(EventEmitter))?;
        declare.declare("EventEmitterAsyncResource")?;
        declare.declare("on")?;
        declare.declare("once")?;
        declare.declare("getEventListeners")?;
        declare.declare("getMaxListeners")?;
        declare.declare("setMaxListeners")?;
        declare.declare("listenerCount")?;
        declare.declare("addAbortListener")?;
        declare.declare("errorMonitor")?;
        declare.declare("captureRejectionSymbol")?;
        declare.declare("captureRejections")?;
        declare.declare("defaultMaxListeners")?;
        declare.declare("init")?;
        declare.declare("usingDomains")?;
        declare.declare("default")?;

        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        let native_ctor = Class::<EventEmitter>::create_constructor(ctx)?
            .expect("Can't create EventEmitter constructor");
        EventEmitter::add_event_emitter_prototype(ctx)?;

        let capture_sym = Symbol::new_global(ctx.clone(), "kCapture")?;
        let mut options = rquickjs::context::EvalOptions::default();
        options.filename = Some("node:events".into());
        let ee_factory: Function<'js> = ctx.eval_with_options(
            r#"(function (nativeCtor, captureSym, validators, registerWrapper) {
  function EventEmitter(options) {
    if (EventEmitter.usingDomains && this) {
      Object.defineProperty(this, "domain", {
        value: process.domain ?? null, writable: true, configurable: true
      });
    }
    if (options !== undefined && options !== null && typeof options === "object") {
      const cr = options.captureRejections;
      if (cr !== undefined) {
        if (typeof cr !== "boolean") {
          throw validators.invalidType("options.captureRejections", "of type boolean", cr);
        }
        Object.defineProperty(this, captureSym, {
          value: cr,
          writable: true,
          configurable: true,
          enumerable: false,
        });
      }
    }
  }

  EventEmitter.prototype = nativeCtor.prototype;
  // Keep the native listener table authoritative. Expose raw once wrappers
  // and symbol keys on inspection without copying listeners on every emit.
  const { eventNames, rawListeners } = EventEmitter.prototype;
  function listenerView() {
    const map = Object.create(null);
    for (const key of eventNames.call(this)) {
      const listeners = rawListeners.call(this, key);
      map[key] = listeners.length === 1 ? listeners[0] : listeners;
    }
    return map;
  }
  for (const [name, getter] of [
    ["_events", listenerView], ["_eventsCount", function () { return eventNames.call(this).length; }],
  ]) {
    Object.defineProperty(EventEmitter.prototype, name, {
      configurable: true, get: getter, set(value) {
        Object.defineProperty(this, name, { value, configurable: true, writable: true, enumerable: true });
      },
    });
  }
  // Keep the JS dispatch site in listener stacks. Native callbacks alone
  // would attribute an exception in a listener to the caller of emit().
  const dispatch = EventEmitter.prototype.emit;
  const apply = Reflect.apply;
  // A subclass (notably Readable) can start work in on/prependListener.
  // Let it observe a real, callable once wrapper, including when it emits
  // synchronously or stores the wrapper without registering it. Plain
  // emitters keep the lazy native path and don't allocate a closure.
  const proto = EventEmitter.prototype;
  const originals = new WeakMap();
  function installOnce(add, once, prepend) {
    const register = proto[add];
    const nativeOnce = proto[once];
    const methods = {
      [add](event, listener) {
        const original = originals.get(listener);
        if (original) return registerWrapper(this, event, original, listener, prepend);
        return apply(register, this, arguments);
      },
      [once](event, listener) {
        if (typeof listener !== "function") return apply(nativeOnce, this, arguments);
        const attach = this[add];
        if (attach === methods[add]) return apply(nativeOnce, this, arguments);
        const emitter = this;
        let fired = false;
        function onceWrapper(...args) {
          if (fired) return;
          fired = true;
          emitter.removeListener(event, onceWrapper);
          return apply(listener, emitter, args);
        }
        onceWrapper.listener = listener;
        originals.set(onceWrapper, listener);
        apply(attach, emitter, [event, onceWrapper]);
        return emitter;
      },
    };
    proto[add] = methods[add];
    proto[once] = methods[once];
  }
  installOnce("on", "once", false);
  installOnce("prependListener", "prependOnceListener", true);
  Object.defineProperty(proto.on, "name", { value: "addListener" });
  proto.addListener = proto.on;
  EventEmitter.prototype.emit = function emit(event) {
    if (EventEmitter.usingDomains && this.domain && this !== process) {
      const domain = this.domain;
      if (event === "error") {
        if (this.listenerCount(event) > 0) return apply(dispatch, this, arguments);
        return domain._emitError(this, arguments[1]);
      }
      domain.enter();
      const result = apply(dispatch, this, arguments);
      domain.exit();
      return result;
    }
    return apply(dispatch, this, arguments);
  };
  Object.defineProperty(nativeCtor.prototype, "constructor", {
    value: EventEmitter,
    writable: true,
    configurable: true,
    enumerable: false,
  });

  let defaultCaptureRejections = false;
  Object.defineProperty(EventEmitter, "captureRejections", {
    enumerable: true,
    configurable: false,
    get() {
      return defaultCaptureRejections;
    },
    set(value) {
      if (typeof value !== "boolean") {
        throw validators.invalidType("EventEmitter.captureRejections", "of type boolean", value);
      }
      defaultCaptureRejections = value;
    },
  });

  EventEmitter.listenerCount = function listenerCount(emitter, event) {
    if (emitter == null || typeof emitter.listenerCount !== "function") {
      throw new TypeError('The "emitter" argument must be an EventEmitter');
    }
    return emitter.listenerCount(event);
  };

  class EventEmitterAsyncResource extends EventEmitter {
    #asyncResource;
    constructor(options) {
      let name;
      if (new.target !== EventEmitterAsyncResource && options?.name === undefined && typeof options !== "string")
        options = { ...options, name: new.target.name };
      let triggerAsyncId;
      let requireManualDestroy;
      let eeOpts;
      if (typeof options === "string") {
        name = options;
      } else if (
        options !== undefined &&
        options !== null &&
        typeof options === "object" &&
        typeof options.name === "string"
      ) {
        name = options.name;
        triggerAsyncId = options.triggerAsyncId;
        requireManualDestroy = options.requireManualDestroy;
        eeOpts = options;
      } else {
        const received =
          options === null || typeof options !== "object"
            ? "undefined"
            : typeof options.name;
        const err = new TypeError(
          'The "options.name" property must be of type string. Received ' + received
        );
        err.code = "ERR_INVALID_ARG_TYPE";
        throw err;
      }
      super(eeOpts);
      const { AsyncResource } = require("node:async_hooks");
      const arOpts = {};
      if (triggerAsyncId !== undefined) arOpts.triggerAsyncId = triggerAsyncId;
      if (requireManualDestroy !== undefined) {
        arOpts.requireManualDestroy = requireManualDestroy;
      }
      this.#asyncResource = new AsyncResource(name, arOpts);
      Object.defineProperty(this.#asyncResource, "eventEmitter", { value: this });
    }

    static #resource(owner) {
      if (!(#asyncResource in owner))
        throw new TypeError("Cannot read private member #asyncResource from an object whose class did not declare it");
      return owner.#asyncResource;
    }

    emit(event, ...args) {
      return EventEmitterAsyncResource.#resource(this).runInAsyncScope(
        () => super.emit(event, ...args),
        this
      );
    }

    emitDestroy() {
      EventEmitterAsyncResource.#resource(this).emitDestroy();
      return this;
    }

    get asyncId() {
      return EventEmitterAsyncResource.#resource(this).asyncId();
    }

    get triggerAsyncId() {
      return EventEmitterAsyncResource.#resource(this).triggerAsyncId();
    }

    get asyncResource() {
      return EventEmitterAsyncResource.#resource(this);
    }
  }

  EventEmitter.init = function init(opts) {
    if (this && typeof this === "object") {
      if (this._events === undefined) {
        this._events = Object.create(null);
        this._eventsCount = 0;
      }
      if (this._maxListeners === undefined) {
        this._maxListeners = undefined;
      }
      if (opts !== undefined && opts !== null && typeof opts === "object") {
        const cr = opts.captureRejections;
        if (cr !== undefined) {
          if (typeof cr !== "boolean") {
            throw validators.invalidType("options.captureRejections", "of type boolean", cr);
          }
          Object.defineProperty(this, captureSym, {
            value: cr,
            writable: true,
            configurable: true,
            enumerable: false,
          });
        }
      }
    }
  };
  EventEmitter.usingDomains = false;
  EventEmitter.EventEmitter = EventEmitter;
  Object.defineProperty(EventEmitter, "EventEmitterAsyncResource", {
    enumerable: true, configurable: true, get() { return EventEmitterAsyncResource; },
  });

  return { EventEmitter, EventEmitterAsyncResource };
})"#,
            options,
        )?;
        let built: Object<'js> = ee_factory.call((
            native_ctor,
            capture_sym,
            lexe_utils::error::validators(ctx)?,
            Func::from(
                |emitter: Object<'js>,
                 event: Value<'js>,
                 original: Function<'js>,
                 wrapper: Function<'js>,
                 prepend: bool| {
                    let ctx = emitter.ctx().clone();
                    EventEmitter::add_listener_inner(
                        This(emitter),
                        ctx,
                        event,
                        original,
                        ListenerOptions {
                            prepend,
                            raw: Some(wrapper),
                            ..Default::default()
                        },
                    )
                },
            ),
        ))?;
        let ctor: Function<'js> = built.get("EventEmitter")?;
        let eear_ctor: Function<'js> = built.get("EventEmitterAsyncResource")?;
        let listener_count_fn: Function<'js> = ctor.get("listenerCount")?;

        // Node: EventEmitter.on(emitter, eventName[, options]) → AsyncIterator
        // Semantics aligned with Node 24.3 (always yield args as array; watermark
        // pause/resume; no event drop over HWM).
        let on_static: Function = ctx.eval(
            r#"(function () {
  return function on(emitter, event, options) {
    if (emitter == null || typeof emitter.on !== "function") {
      throw new TypeError('The "emitter" argument must be an EventEmitter');
    }
    if (options === undefined || options === null) {
      options = {};
    } else if (typeof options !== "object" || Array.isArray(options)) {
      throw new TypeError('The "options" argument must be of type object. Received ' + options);
    }

    const signal = options.signal;
    if (signal != null) {
      if (typeof signal !== "object" || typeof signal.aborted !== "boolean") {
        throw new TypeError('The "options.signal" property must be an AbortSignal.');
      }
      if (signal.aborted) {
        const err = new Error("The operation was aborted");
        err.name = "AbortError";
        if (signal.reason !== undefined) {
          try { err.cause = signal.reason; } catch (_) {}
        }
        throw err;
      }
    }

    const closeEvents = options.close;
    if (closeEvents != null && !Array.isArray(closeEvents)) {
      throw new TypeError('The "options.close" property must be an array. Received ' + closeEvents);
    }
    const closes = closeEvents || [];

    function validatePositiveInteger(value, name) {
      if (typeof value !== "number" || !Number.isInteger(value) || value < 1 || !Number.isFinite(value)) {
        throw new TypeError('The "' + name + '" property must be a positive integer. Received ' + value);
      }
      return value;
    }

    // Support both highWaterMark/highWatermark and lowWaterMark/lowWatermark (Node).
    const highWaterMark = validatePositiveInteger(
      options.highWaterMark ?? options.highWatermark ?? Number.MAX_SAFE_INTEGER,
      "options.highWaterMark"
    );
    const lowWaterMark = validatePositiveInteger(
      options.lowWaterMark ?? options.lowWatermark ?? 1,
      "options.lowWaterMark"
    );

    const queue = [];
    const waiters = [];
    let finished = false;
    let error = null;
    let paused = false;

    function maybePause() {
      if (!paused && queue.length > highWaterMark && typeof emitter.pause === "function") {
        paused = true;
        try { emitter.pause(); } catch (_) {}
      }
    }

    function maybeResume() {
      if (paused && queue.length < lowWaterMark && typeof emitter.resume === "function") {
        paused = false;
        try { emitter.resume(); } catch (_) {}
      }
    }

    function rejectAll(err) {
      while (waiters.length) {
        const w = waiters.shift();
        try { w.reject(err); } catch (_) {}
      }
    }

    function resolveAllDone() {
      const result = { value: undefined, done: true };
      while (waiters.length) {
        const w = waiters.shift();
        try { w.resolve(result); } catch (_) {}
      }
    }

    function onData() {
      if (finished) return;
      // Always yield args as an array (never unwrap a single arg).
      const value = Array.prototype.slice.call(arguments);
      if (waiters.length) {
        const w = waiters.shift();
        w.resolve({ value: value, done: false });
      } else {
        queue.push(value);
        // Do NOT drop events over HWM — pause the source once instead.
        maybePause();
      }
    }

    function onError(err) {
      if (finished) return;
      error = err;
      finished = true;
      cleanup();
      paused = false;
      rejectAll(err);
    }

    function onClose() {
      if (finished) return;
      finished = true;
      cleanup();
      paused = false;
      resolveAllDone();
    }

    function cleanup() {
      try {
        if (typeof emitter.off === "function") emitter.off(event, onData);
        else if (typeof emitter.removeListener === "function") emitter.removeListener(event, onData);
      } catch (_) {}
      try {
        if (typeof emitter.off === "function") emitter.off("error", onError);
        else if (typeof emitter.removeListener === "function") emitter.removeListener("error", onError);
      } catch (_) {}
      for (let i = 0; i < closes.length; i++) {
        const ce = closes[i];
        try {
          if (typeof emitter.off === "function") emitter.off(ce, onClose);
          else if (typeof emitter.removeListener === "function") emitter.removeListener(ce, onClose);
        } catch (_) {}
      }
      if (signal && typeof signal.removeEventListener === "function") {
        try { signal.removeEventListener("abort", onAbort); } catch (_) {}
      }
    }

    function makeAbortError() {
      const err = new Error("The operation was aborted");
      err.name = "AbortError";
      if (signal && signal.reason !== undefined) {
        try { err.cause = signal.reason; } catch (_) {}
      }
      return err;
    }

    function onAbort() {
      if (finished) return;
      error = makeAbortError();
      finished = true;
      cleanup();
      paused = false;
      rejectAll(error);
    }

    emitter.on(event, onData);
    if (event !== "error" && typeof emitter.on === "function") {
      emitter.on("error", onError);
    }
    for (let i = 0; i < closes.length; i++) {
      emitter.on(closes[i], onClose);
    }
    if (signal && typeof signal.addEventListener === "function") {
      signal.addEventListener("abort", onAbort, { once: true });
    }

    return {
      [Symbol.asyncIterator]() { return this; },
      [Symbol.for("nodejs.watermarkData")]: {
        get size() { return queue.length; },
        get low() { return lowWaterMark; },
        get high() { return highWaterMark; },
        get isPaused() { return paused; },
      },
      next() {
        if (error) return Promise.reject(error);
        if (queue.length) {
          const value = queue.shift();
          maybeResume();
          return Promise.resolve({ value: value, done: false });
        }
        if (finished) return Promise.resolve({ value: undefined, done: true });
        return new Promise(function (resolve, reject) {
          waiters.push({ resolve: resolve, reject: reject });
        });
      },
      return() {
        if (!finished) {
          finished = true;
          cleanup();
          paused = false;
          resolveAllDone();
        }
        return Promise.resolve({ value: undefined, done: true });
      },
      throw(err) {
        if (!finished) {
          finished = true;
          cleanup();
          paused = false;
        }
        error = err;
        rejectAll(err);
        return Promise.reject(err);
      },
    };
  };
})()"#,
        )?;
        ctor.set("on", on_static.clone())?;

        // Nodes' module-level helpers. Kept in one eval so they share the
        // AbortError shaping used by `on`.
        let helpers: Function = ctx.eval(
            r#"(function (EventEmitter) {
  function abortError(signal) {
    const err = new Error("The operation was aborted");
    err.name = "AbortError";
    err.code = "ABORT_ERR";
    if (signal && signal.reason !== undefined) {
      try { err.cause = signal.reason; } catch (_) {}
    }
    return err;
  }

  function invalidType(message) {
    return Object.assign(new TypeError(message), {code: "ERR_INVALID_ARG_TYPE"});
  }

  async function once(emitter, name, options = {}) {
    const node = typeof emitter?.once === "function";
    if (!node && typeof emitter?.addEventListener !== "function") {
      throw invalidType('The "emitter" argument must be an EventEmitter or EventTarget');
    }
    if (name === undefined) throw invalidType('The "event" argument must be specified');
    if (options === null || typeof options !== "object" || Array.isArray(options)) {
      throw invalidType('The "options" argument must be of type object.');
    }
    const {signal} = options;
    if (signal !== undefined) {
      if (typeof signal?.aborted !== "boolean" || typeof signal.addEventListener !== "function") {
        throw invalidType('The "options.signal" property must be an AbortSignal.');
      }
      if (signal.aborted) throw abortError(signal);
    }
    return new Promise((resolve, reject) => {
      let subscription;
      function cleanup() {
        if (node) {
          emitter.removeListener(name, resolver);
          if (name !== "error") emitter.removeListener("error", errorListener);
        } else {
          emitter.removeEventListener(name, resolver);
        }
        subscription?.[Symbol.dispose]();
      }
      function errorListener(err) {
        cleanup();
        reject(err);
      }
      function resolver(...args) {
        cleanup();
        resolve(args);
      }
      if (node) {
        emitter.once(name, resolver);
        if (name !== "error") emitter.once("error", errorListener);
      } else {
        emitter.addEventListener(name, resolver, {once: true});
      }
      if (signal) subscription = addAbortListener(signal, () => errorListener(abortError(signal)));
    });
  }

  function getEventListeners(emitter, name) {
    if (name === undefined && typeof emitter?.addEventListener === "function") return [];
    if (typeof emitter?.listeners === "function") return emitter.listeners(name);
    const targetListeners = emitter?.[Symbol.for("lexe.event.listeners")];
    if (targetListeners) return targetListeners.call(emitter, name);
    throw invalidType('The "emitter" argument must be an EventEmitter or EventTarget');
  }

  function getMaxListeners(emitter) {
    if (typeof emitter?.getMaxListeners === "function") {
      return emitter.getMaxListeners();
    }
    if (typeof emitter?.addEventListener === "function") {
      return emitter[EventEmitter.kMaxEventTargetListeners] ??
        (typeof AbortSignal === "function" && emitter instanceof AbortSignal ? 0 : EventEmitter.defaultMaxListeners);
    }
    throw invalidType('The "emitter" argument must be an EventEmitter or EventTarget');
  }

  let defaultMaxListeners = 10;
  Object.defineProperty(EventEmitter, "defaultMaxListeners", {
    enumerable: true,
    get: () => defaultMaxListeners,
    set(value) {
      if (typeof value !== "number")
        throw invalidType('The "defaultMaxListeners" argument must be of type number');
      if (!(value >= 0))
        throw Object.assign(new RangeError('The value of "defaultMaxListeners" is out of range. It must be a non-negative number. Received ' + String(value)), { code: "ERR_OUT_OF_RANGE" });
      defaultMaxListeners = value;
    },
  });

  function setMaxListeners(n = EventEmitter.defaultMaxListeners, ...targets) {
    if (typeof n !== "number") throw invalidType('The "n" argument must be of type number');
    if (n !== n || n < 0) {
      throw Object.assign(new RangeError('The value of "n" is out of range. It must be a non-negative number. Received ' + n),
                          {code: "ERR_OUT_OF_RANGE"});
    }
    if (!targets.length) EventEmitter.defaultMaxListeners = n;
    for (const target of targets) {
      if (typeof target?.setMaxListeners === "function") target.setMaxListeners(n);
      else if (typeof target?.addEventListener === "function") {
        target[EventEmitter.kMaxEventTargetListeners] = n;
        target[EventEmitter.kMaxEventTargetListenersWarned] = false;
      } else {
        throw invalidType('The "eventTargets" argument must be an EventEmitter or EventTarget');
      }
    }
  }

  function addAbortListener(signal, listener) {
    if (signal == null || typeof signal !== "object" ||
        typeof signal.aborted !== "boolean" || typeof signal.addEventListener !== "function") {
      const error = new TypeError('The "signal" argument must be an AbortSignal');
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }
    if (typeof listener !== "function") {
      const error = new TypeError('The "listener" argument must be of type function');
      error.code = "ERR_INVALID_ARG_TYPE";
      throw error;
    }

    let removeEventListener;
    if (signal.aborted) {
      // Node defers the callback so callers can finish wiring up first.
      queueMicrotask(function () { listener(); });
    } else {
      signal.addEventListener("abort", listener, {
        once: true,
        [Symbol.for("lexe.event.resistStop")]: true,
      });
      removeEventListener = function () {
        signal.removeEventListener("abort", listener);
      };
    }
    return {
      [Symbol.dispose]() {
        if (removeEventListener) removeEventListener();
      },
    };
  }

  return {
    once,
    getEventListeners,
    getMaxListeners,
    setMaxListeners,
    addAbortListener,
  };
})"#,
        )?;
        let helpers: Object = helpers.call((ctor.clone(),))?;

        // Node hangs these helpers off the EventEmitter constructor too, because
        // the module's default export *is* that constructor.
        for name in [
            "once",
            "getEventListeners",
            "getMaxListeners",
            "setMaxListeners",
            "addAbortListener",
        ] {
            let f: Function = helpers.get(name)?;
            exports.export(name, f.clone())?;
            ctor.set(name, f)?;
        }

        // Well-known symbols/props Node hangs off the constructor.
        ctor.set(
            "errorMonitor",
            ctx.eval::<Value, _>("Symbol.for('events.errorMonitor')")?,
        )?;
        ctor.set(
            "captureRejectionSymbol",
            ctx.eval::<Value, _>("Symbol.for('nodejs.rejection')")?,
        )?;
        exports.export(
            "errorMonitor",
            ctx.eval::<Value, _>("Symbol.for('events.errorMonitor')")?,
        )?;
        exports.export(
            "captureRejectionSymbol",
            ctx.eval::<Value, _>("Symbol.for('nodejs.rejection')")?,
        )?;
        exports.export("captureRejections", false)?;
        exports.export("defaultMaxListeners", 10i32)?;
        exports.export("init", ctor.get::<_, Function>("init")?)?;
        let k_max_et_listeners: Value = ctx.eval("Symbol('events.maxEventTargetListeners')")?;
        let k_max_et_warned: Value = ctx.eval("Symbol('events.maxEventTargetListenersWarned')")?;
        ctor.prop("kMaxEventTargetListeners", k_max_et_listeners)?;
        ctor.prop("kMaxEventTargetListenersWarned", k_max_et_warned)?;
        exports.export("usingDomains", false)?;
        exports.export("listenerCount", listener_count_fn)?;
        exports.export("EventEmitterAsyncResource", eear_ctor)?;

        // Kept on the runtime globals (not on `globalThis`) so prototype methods
        // can read `defaultMaxListeners` / `captureRejections` without threading through Rust.
        ctx.globals().prop(
            "__lexeEventEmitterCtor",
            rquickjs::object::Property::from(ctor.clone())
                .configurable()
                .writable(),
        )?;

        exports.export(stringify!(EventEmitter), ctor.clone())?;
        exports.export("on", on_static)?;
        exports.export("default", ctor)?;

        Ok(())
    }
}

impl From<EventsModule> for ModuleInfo<EventsModule> {
    fn from(val: EventsModule) -> Self {
        ModuleInfo {
            name: "events",
            module: val,
        }
    }
}

pub fn install_event_handlers<'js>(
    ctx: &Ctx<'js>,
    proto: &Object<'js>,
    names: &[&str],
) -> Result<()> {
    let install: Function = ctx.eval(include_str!("event_handlers.js"))?;
    install.call((proto.clone(), names.to_vec()))
}

pub fn init(ctx: &Ctx<'_>) -> Result<()> {
    let globals = ctx.globals();

    if globals.contains_key("EventTarget")?
        && globals.contains_key("ProgressEvent")?
        && globals.contains_key("MessageEvent")?
        && globals.contains_key("ErrorEvent")?
        && globals.contains_key("CloseEvent")?
    {
        return Ok(());
    }

    Class::<EventTarget>::define(&globals)?;
    Class::<CustomEvent>::define(&globals)?;
    Class::<Event>::define(&globals)?;
    Class::<ProgressEvent>::define(&globals)?;
    Class::<MessageEvent>::define(&globals)?;
    Class::<ErrorEvent>::define(&globals)?;
    Class::<CloseEvent>::define(&globals)?;

    if let (Some(event_proto), Some(event_ctor)) = (
        Class::<Event>::prototype(ctx)?,
        globals.get::<_, Option<Object>>("Event")?,
    ) {
        if let Some(ce_proto) = Class::<CustomEvent>::prototype(ctx)? {
            let _ = ce_proto.set_prototype(Some(&event_proto));
        }
        if let Some(ce_ctor) = globals.get::<_, Option<Object>>("CustomEvent")? {
            let _ = ce_ctor.set_prototype(Some(&event_ctor));
        }
        if let Some(pe_proto) = Class::<ProgressEvent>::prototype(ctx)? {
            let _ = pe_proto.set_prototype(Some(&event_proto));
        }
        if let Some(pe_ctor) = globals.get::<_, Option<Object>>("ProgressEvent")? {
            let _ = pe_ctor.set_prototype(Some(&event_ctor));
        }
        if let Some(me_proto) = Class::<MessageEvent>::prototype(ctx)? {
            let _ = me_proto.set_prototype(Some(&event_proto));
        }
        if let Some(me_ctor) = globals.get::<_, Option<Object>>("MessageEvent")? {
            let _ = me_ctor.set_prototype(Some(&event_ctor));
        }
        if let Some(ee_proto) = Class::<ErrorEvent>::prototype(ctx)? {
            let _ = ee_proto.set_prototype(Some(&event_proto));
        }
        if let Some(ee_ctor) = globals.get::<_, Option<Object>>("ErrorEvent")? {
            let _ = ee_ctor.set_prototype(Some(&event_ctor));
        }
        if let Some(cle_proto) = Class::<CloseEvent>::prototype(ctx)? {
            let _ = cle_proto.set_prototype(Some(&event_proto));
        }
        if let Some(cle_ctor) = globals.get::<_, Option<Object>>("CloseEvent")? {
            let _ = cle_ctor.set_prototype(Some(&event_ctor));
        }
    }

    let install: Function = ctx.eval(include_str!("event.js"))?;
    install.call::<_, ()>((Func::from(event::reinitialize), Func::from(event_now_ms)))?;

    EventTarget::add_event_target_prototype(ctx)?;

    Ok(())
}
