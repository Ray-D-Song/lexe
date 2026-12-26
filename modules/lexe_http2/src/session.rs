// SPDX-License-Identifier: Apache-2.0

use crate::wire::{Link, SessionIo};
use lexe_buffer::Buffer;
use lexe_timers::IdleTimeout;
use lexe_utils::bytes::ObjectBytes;
use rquickjs::{prelude::This, Ctx, Function, Object, Result, Symbol, Value};
use std::{cell::RefCell, rc::Rc};
use tokio::io::AsyncWrite;

// h2 couples stream and connection credit. Leave room for other streams when
// a slow reader occupies its full stream window. This grants credit only, it
// does not allocate a buffer or enlarge the individual stream windows.
pub(super) const CONNECTION_WINDOW: u32 = 1024 * 1024;

pub(crate) struct Control<'js> {
    link: Rc<Link>,
    notify: Function<'js>,
    initial: Vec<u8>,
    update: Rc<RefCell<Option<Vec<u8>>>>,
    window: u32,
    applied_target: Option<u32>,
    pending: bool,
    server: bool,
    idle: IdleTimeout,
}

fn pairs(bytes: &[u8]) -> impl Iterator<Item = (u16, u32)> + '_ {
    bytes.chunks_exact(6).map(|entry| {
        (
            u16::from_be_bytes(entry[..2].try_into().unwrap()),
            u32::from_be_bytes(entry[2..].try_into().unwrap()),
        )
    })
}

impl<'js> Control<'js> {
    pub fn new(
        ctx: &Ctx<'js>,
        session: &Object<'js>,
        options: Option<&Object<'js>>,
        server: bool,
        idle: IdleTimeout,
    ) -> Result<Self> {
        let init: Function = session.get(Symbol::new_global(ctx.clone(), "lexe.http2.session")?)?;
        let link = Link::new(server);
        let update = Rc::new(RefCell::new(None));
        let target = link.clone();
        let queue = update.clone();
        let send = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, kind: String, data: Value<'js>| -> Result<()> {
                if kind == "window" {
                    if let Some(n) = data
                        .as_number()
                        .filter(|n| (0.0..=2147483647.0).contains(n))
                    {
                        target.target_window.set(Some(n as u32));
                        target.ready.notify_one();
                    }
                    return Ok(());
                }
                let bytes = ObjectBytes::from(&ctx, &data)?.into_bytes(&ctx)?;
                if kind == "ping" && bytes.len() == 8 {
                    target.ping(&bytes);
                } else if kind == "settings" {
                    queue.replace(Some(bytes));
                    target.ready.notify_one();
                }
                Ok(())
            },
        )?;
        let state = link.clone();
        let snapshot = Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Object<'js>> {
            let out = Object::new(ctx)?;
            let effective = i64::from(state.target_window.get().unwrap_or(CONNECTION_WINDOW));
            let window = state.local_window.get();
            out.set("effectiveLocalWindowSize", effective)?;
            out.set("effectiveRecvDataLength", (effective - window).max(0))?;
            out.set("nextStreamID", state.next_stream.get())?;
            out.set("localWindowSize", window)?;
            out.set("lastProcStreamID", state.last_stream.get())?;
            out.set("remoteWindowSize", state.remote_window.get())?;
            out.set(
                "outboundQueueSize",
                state.pings.borrow().len() / 17 + usize::from(state.settings.borrow().is_some()),
            )?;
            // h2 does not expose the sizes of its HPACK dynamic tables.
            out.set("deflateDynamicTableSize", 0)?;
            out.set("inflateDynamicTableSize", 0)?;
            Ok(out)
        })?;
        let result: Object = init.call((
            This(session.clone()),
            options.cloned(),
            server,
            send,
            snapshot,
        ))?;
        let initial = ObjectBytes::from(ctx, &result.get("initial")?)?.into_bytes(ctx)?;
        let window = pairs(&initial)
            .find(|(id, _)| *id == 4)
            .map_or(65535, |(_, value)| value);
        Ok(Self {
            link,
            notify: result.get("notify")?,
            initial,
            update,
            window,
            server,
            idle,
            pending: false,
            applied_target: None,
        })
    }

    pub fn client_builder(&self, cap: u32) -> h2::client::Builder {
        let mut builder = h2::client::Builder::new();
        builder.initial_connection_window_size(CONNECTION_WINDOW);
        builder.initial_max_send_streams(cap as usize);
        for (id, value) in pairs(&self.initial) {
            match id {
                1 => builder.header_table_size(value),
                2 => builder.enable_push(value != 0),
                3 => builder.max_concurrent_streams(value),
                4 => builder.initial_window_size(value),
                5 => builder.max_frame_size(value),
                6 => builder.max_header_list_size(value),
                _ => continue,
            };
        }
        builder
    }

    pub fn server_builder(&self) -> h2::server::Builder {
        let mut builder = h2::server::Builder::new();
        builder.initial_connection_window_size(CONNECTION_WINDOW);
        for (id, value) in pairs(&self.initial) {
            match id {
                3 => builder.max_concurrent_streams(value),
                4 => builder.initial_window_size(value),
                5 => builder.max_frame_size(value),
                6 => builder.max_header_list_size(value),
                8 if value != 0 => builder.enable_connect_protocol(),
                _ => continue,
            };
        }
        builder
    }

    pub fn wrap<T: AsyncWrite + Unpin>(&self, io: T) -> SessionIo<T> {
        if pairs(&self.initial).any(|(id, _)| {
            if self.server {
                !matches!(id, 3..=6 | 8)
            } else {
                !(1..=6).contains(&id)
            }
        }) {
            self.link.settings.replace(Some(self.initial.clone()));
        }
        SessionIo::new(io, self.link.clone(), self.server)
    }

    pub fn connected(&self) -> Result<()> {
        self.notify.call(("connected",))
    }

    pub async fn ready(&self) {
        self.link.ready.notified().await;
    }

    pub fn target_change(&mut self) -> Option<u32> {
        let target = self.link.target_window.get();
        if target == self.applied_target {
            return None;
        }
        self.applied_target = target;
        target
    }

    pub fn has_update(&self) -> bool {
        self.pending || self.update.borrow().is_some()
    }

    pub fn deliver(&mut self) -> Result<()> {
        loop {
            let event = self.link.events.borrow_mut().pop_front();
            let Some((name, payload)) = event else { break };
            self.idle.touch();
            if name == "ack" {
                self.pending = false;
            }
            self.notify.call::<_, ()>((name, Buffer(payload)))?;
        }
        Ok(())
    }

    /// h2 permits a single outstanding settings update. Its public runtime
    /// setter covers the stream window. Use it to keep h2's ACK state in
    /// sync and include the other requested fields in that same frame.
    pub fn submit(&mut self, submit: impl FnOnce(u32) -> std::result::Result<(), h2::Error>) {
        let mut update = self.update.borrow_mut();
        let Some(payload) = update.as_ref() else {
            return;
        };
        let window = pairs(payload)
            .find(|(id, _)| *id == 4)
            .map_or(self.window, |(_, value)| value);
        if submit(window).is_ok() {
            self.pending = true;
            self.window = window;
            self.link.settings.replace(update.take());
        }
    }
}
