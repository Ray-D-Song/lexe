// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, RwLock,
    },
};

use lexe_context::CtxExtension;
use lexe_events::{Emitter, EventEmitter, EventList};
use lexe_utils::event_loop::{self, EventLoopRef};
use notify::{
    event::ModifyKind, Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher,
};
use rquickjs::{
    class::{Trace, Tracer},
    prelude::{Opt, This},
    Class, Ctx, Exception, Function, IntoJs, JsLifetime, Result, Value,
};
use tokio::sync::mpsc;

enum WatchMessage {
    Event {
        event_type: &'static str,
        filename: Option<PathBuf>,
    },
    Error(String),
}

#[rquickjs::class]
pub struct FSWatcher<'js> {
    emitter: EventEmitter<'js>,
    watcher: Option<RecommendedWatcher>,
    closed: Arc<AtomicBool>,
    loop_ref: Arc<EventLoopRef>,
}

unsafe impl<'js> JsLifetime<'js> for FSWatcher<'js> {
    type Changed<'to> = FSWatcher<'to>;
}

impl<'js> Trace<'js> for FSWatcher<'js> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        self.emitter.trace(tracer);
    }
}

impl<'js> Emitter<'js> for FSWatcher<'js> {
    fn get_event_list(&self) -> Arc<RwLock<EventList<'js>>> {
        self.emitter.get_event_list()
    }
}

#[rquickjs::methods]
impl<'js> FSWatcher<'js> {
    #[qjs(constructor)]
    pub fn constructor(ctx: Ctx<'js>) -> Result<Class<'js, Self>> {
        Err(Exception::throw_type(
            &ctx,
            "FSWatcher cannot be constructed directly.",
        ))
    }

    pub fn close(this: This<Class<'js, Self>>, ctx: Ctx<'js>) -> Result<()> {
        let should_emit = Self::close_inner(&this);
        if should_emit {
            // Release the handle synchronously, but resolve the listeners on
            // the next tick so a caller may subscribe just after close().
            let emit = Function::new(ctx.clone(), |ctx: Ctx<'js>, watcher: Class<'js, Self>| {
                Self::emit_str(watcher, &ctx, "close", vec![], false)
            })?;
            lexe_utils::ctx::next_tick(&ctx, emit.into_value(), (this.0,))?;
        }
        Ok(())
    }

    #[qjs(rename = "ref")]
    pub fn r#ref(this: This<Class<'js, Self>>) -> Result<Class<'js, Self>> {
        if !this.borrow().closed.load(Ordering::SeqCst) {
            this.borrow().loop_ref.reference();
        }
        Ok(this.0)
    }

    pub fn unref(this: This<Class<'js, Self>>) -> Result<Class<'js, Self>> {
        this.borrow().loop_ref.unreference();
        Ok(this.0)
    }
}

impl<'js> FSWatcher<'js> {
    fn new(
        ctx: Ctx<'js>,
        path: String,
        options: WatchOptions,
        listener: Option<Function<'js>>,
    ) -> Result<Class<'js, Self>> {
        let encoding = crate::realpath::RealpathOptions::new(&ctx, options.encoding)?;
        // Keep the caller's spelling for errors, including when the backend
        // reports a failure between this lookup and watcher registration.
        let fail = |err| watch_error(&ctx, &path, err);
        let metadata = std::fs::metadata(&path).map_err(fail)?;
        let watch_path = std::path::absolute(&path).map_err(fail)?;
        let base_path = if metadata.is_dir() {
            watch_path.clone()
        } else {
            watch_path
                .parent()
                .unwrap_or_else(|| Path::new(""))
                .to_path_buf()
        };
        let closed = Arc::new(AtomicBool::new(false));
        let closed_callback = closed.clone();
        let (tx, mut rx) = mpsc::unbounded_channel();

        let recursive = options.recursive;
        let scan_base = base_path.clone();
        let mut watcher = RecommendedWatcher::new(
            move |result: notify::Result<Event>| {
                if closed_callback.load(Ordering::SeqCst) {
                    return;
                }

                let message = match result {
                    // inotify also reports reads by the watcher itself.
                    Ok(event) if matches!(event.kind, EventKind::Access(_)) => return,
                    Ok(event) => map_event(event, &base_path),
                    Err(err) => WatchMessage::Error(err.to_string()),
                };
                let _ = tx.send(message);
            },
            Config::default().with_follow_symlinks(!recursive),
        )
        .map_err(|err| watch_backend_error(&ctx, &path, err))?;

        watcher
            .watch(
                &watch_path,
                if options.recursive {
                    RecursiveMode::Recursive
                } else {
                    RecursiveMode::NonRecursive
                },
            )
            .map_err(|err| watch_backend_error(&ctx, &path, err))?;

        let rt_ptr = unsafe { rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
        let rt_key = event_loop::rt_key_from_ptr(rt_ptr as *mut std::ffi::c_void);
        let loop_ref = EventLoopRef::new_referenced_named(rt_key, "FSWatcher");
        if !options.persistent {
            loop_ref.unreference();
        }

        let instance = Class::instance(
            ctx.clone(),
            Self {
                emitter: EventEmitter::new(),
                watcher: Some(watcher),
                closed,
                loop_ref,
            },
        )?;

        if let Some(listener) = listener {
            Self::add_event_listener_str(instance.clone(), &ctx, "change", listener, false, false)?;
        }

        let request = lexe_async_hooks::NativeRequest::with_handle(
            &ctx,
            "FSEVENTWRAP",
            instance.clone().into_value().into_object().unwrap(),
        )?;
        let instance_for_task = instance.clone();
        let mut pending = std::collections::VecDeque::new();
        let ctx_for_task = ctx.clone();
        let loop_ref = instance.borrow().loop_ref.clone();
        ctx.spawn_exit_simple(async move {
            loop {
                if !event_loop::keeps_event_loop_alive(&loop_ref) {
                    break;
                }

                tokio::select! {
                    _ = event_loop::wait_until_io_unref(loop_ref.clone()) => {
                        break;
                    }
                    message = async {
                        match pending.pop_front() {
                            Some(message) => Some(message),
                            None => rx.recv().await,
                        }
                    } => {
                        let Some(message) = message else {
                            break;
                        };

                        if instance_for_task.borrow().closed.load(Ordering::SeqCst) {
                            break;
                        }

                        match message {
                            WatchMessage::Event {
                                event_type,
                                filename,
                            } => {
                                // A new directory can already contain files by the time
                                // inotify attaches a watch. Reconcile it once on creation.
                                if recursive && event_type == "rename" {
                                    if let Some(name) = &filename {
                                        let dir = scan_base.join(name);
                                        if dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                                            if let Ok(mut entries) = tokio::fs::read_dir(dir).await {
                                                while let Ok(Some(entry)) = entries.next_entry().await {
                                                    pending.push_back(WatchMessage::Event {
                                                        event_type: "rename",
                                                        filename: Some(name.join(entry.file_name())),
                                                    });
                                                }
                                            }
                                        }
                                    }
                                }
                                let event_type = event_type.into_js(&ctx_for_task)?;
                                let filename = match filename {
                                    Some(name) => encoding.encode_path(&ctx_for_task, name)?,
                                    None => Value::new_null(ctx_for_task.clone()),
                                };
                                let _scope = request.enter()?;
                                Self::emit_str(
                                    instance_for_task.clone(),
                                    &ctx_for_task,
                                    "change",
                                    vec![event_type, filename],
                                    false,
                                )?;
                            },
                            WatchMessage::Error(message) => {
                                let error = Exception::from_message(ctx_for_task.clone(), &message)?;
                                let _scope = request.enter()?;
                                Self::emit_str(
                                    instance_for_task.clone(),
                                    &ctx_for_task,
                                    "error",
                                    vec![error.into()],
                                    false,
                                )?;
                            },
                        }
                    }
                }
            }
            Ok(())
        });

        Ok(instance)
    }

    fn close_inner(this: &This<Class<'js, Self>>) -> bool {
        let mut borrow = this.borrow_mut();
        if borrow.closed.swap(true, Ordering::SeqCst) {
            return false;
        }
        borrow.watcher.take();
        borrow.loop_ref.unreference();
        true
    }
}

struct WatchOptions {
    recursive: bool,
    persistent: bool,
    encoding: Option<String>,
}

impl Default for WatchOptions {
    fn default() -> Self {
        Self {
            recursive: false,
            persistent: true,
            encoding: None,
        }
    }
}

pub fn watch<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    options_or_listener: Opt<Value<'js>>,
    listener: Opt<Function<'js>>,
) -> Result<Class<'js, FSWatcher<'js>>> {
    let path = crate::realpath::validated_path(&ctx, path)?;
    lexe_utils::permissions::ensure_fs_read(&ctx, &path)?;
    let mut options = WatchOptions::default();
    let mut listener = listener.0;
    let mut signal: Option<rquickjs::Object<'js>> = None;

    if let Some(value) = options_or_listener.0 {
        if let Some(function) = value.as_function() {
            listener = Some(function.clone());
        } else if let Some(s) = value.as_string() {
            options.encoding = Some(s.to_string()?);
        } else if let Some(object) = value.as_object() {
            let recursive: Value = object.get("recursive")?;
            if !recursive.is_undefined() {
                options.recursive = recursive.as_bool().ok_or_else(|| {
                    lexe_utils::error::invalid_arg(
                        &ctx,
                        "options.recursive",
                        "boolean",
                        Some(&recursive),
                    )
                })?;
            }
            if let Ok(Some(persistent)) = object.get::<_, Option<bool>>("persistent") {
                options.persistent = persistent;
            }
            if let Ok(Some(enc)) = object.get::<_, Option<String>>("encoding") {
                options.encoding = Some(enc);
            }
            signal = crate::read_file::signal_from_options(&ctx, &value)?;
        } else if !value.is_undefined() && !value.is_null() {
            return Err(Exception::throw_type(
                &ctx,
                "The \"options\" argument must be an object, string, or function.",
            ));
        }
    }

    let watcher = FSWatcher::new(ctx.clone(), path, options, listener)?;
    if let Some(sig) = signal {
        let wire: Function<'js> = ctx.eval(
            r#"(function(watcher, signal) {
  const close = () => watcher.close();
  if (signal.aborted) {
    const schedule = globalThis[Symbol.for("lexe.process")]?.nextTick ?? queueMicrotask;
    schedule(close);
    return;
  }
  signal.addEventListener("abort", close, { [Symbol.for("lexe.event.resistStop")]: true });
  watcher.once("close", () => signal.removeEventListener("abort", close));
})"#,
        )?;
        if let Err(error) = wire.call::<_, ()>((watcher.clone(), sig)) {
            FSWatcher::close_inner(&This(watcher));
            return Err(error);
        }
    }
    Ok(watcher)
}

fn watch_error(ctx: &Ctx<'_>, path: &str, err: std::io::Error) -> rquickjs::Error {
    match crate::errors::create_fs_error(ctx, err, "watch", path) {
        Ok(error) => {
            if let Err(err) = error.as_object().set("filename", path) {
                return err;
            }
            error.throw()
        },
        Err(err) => err,
    }
}

fn watch_backend_error(ctx: &Ctx<'_>, path: &str, err: notify::Error) -> rquickjs::Error {
    match err.kind {
        notify::ErrorKind::Io(io) => watch_error(ctx, path, io),
        notify::ErrorKind::PathNotFound => {
            watch_error(ctx, path, std::io::Error::from_raw_os_error(libc::ENOENT))
        },
        _ => Exception::throw_message(ctx, &err.to_string()),
    }
}

fn map_event(event: Event, base_path: &Path) -> WatchMessage {
    let event_type = match event.kind {
        EventKind::Create(_) | EventKind::Remove(_) => "rename",
        EventKind::Modify(ModifyKind::Name(_))
        | EventKind::Modify(ModifyKind::Any)
        | EventKind::Modify(ModifyKind::Other) => "rename",
        EventKind::Modify(_) => "change",
        EventKind::Any | EventKind::Access(_) | EventKind::Other => "change",
    };

    let filename = event.paths.first().and_then(|path| {
        if let Ok(path) = path.strip_prefix(base_path) {
            Some(path.to_path_buf())
        } else {
            path.file_name().map(PathBuf::from)
        }
    });

    WatchMessage::Event {
        event_type,
        filename,
    }
}
