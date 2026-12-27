// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use rquickjs::{prelude::Opt, Class, Ctx, Exception, Function, Object, Result, Value};

use crate::{server::Http2Server, stream::Http2Stream};

const WRAP_KEY: &str = "__lexeWrapRequestResponse";

// In-memory duplex sessions do not own a socket reference. An outstanding
// file operation still needs the loop until its last DATA frame is sent.
fn retain_file_transfer(ctx: Ctx<'_>) -> Result<Function<'_>> {
    let rt = lexe_utils::perf::rt_key_for_ctx(&ctx);
    let handle = lexe_utils::event_loop::EventLoopRef::new_referenced_named(rt, "FSReqCallback");
    Function::new(ctx, move || handle.unreference())
}

pub fn init_compat_classes<'js>(ctx: &Ctx<'js>, default: &Object<'js>) -> Result<()> {
    let factory: Function = ctx.eval(include_str!("compat.js"))?;
    let stream_ctor: Value = default.get("Http2Stream")?;
    let init: Function = ctx.eval(include_str!("stream_lifecycle.js"))?;
    let proto = Class::<Http2Stream>::prototype(ctx)?
        .ok_or_else(|| Exception::throw_type(ctx, "Http2Stream prototype missing"))?;
    let files: Function = ctx.eval(include_str!("file_response.js"))?;
    let validators = lexe_utils::error::validators(ctx)?;
    let field_factory: Function = ctx.eval(include_str!("headers.js"))?;
    let fields: Object = field_factory.call((validators.clone(),))?;
    let has_duplex = init.call::<_, bool>((
        proto.clone(),
        files,
        rquickjs::prelude::Func::from(retain_file_transfer),
        rquickjs::prelude::Func::from(Http2Stream::close_reader),
        rquickjs::prelude::Func::from(Http2Stream::discard_request),
        fields.clone(),
        Class::<crate::client::ClientHttp2Session>::prototype(ctx)?.unwrap(),
    ))?;
    if !has_duplex {
        // Embedded ESM contexts can install the native module without a
        // CommonJS loader. Keep their event-only interface available.
        use lexe_events::{Emitter, EventEmitter};
        proto.set_prototype(Some(&EventEmitter::add_event_emitter_prototype(ctx)?))?;
    }
    let helper: Object = factory.call((default.clone(), stream_ctor, validators, fields))?;
    let wrap_fn: Function = helper.get("wrapRequestResponse")?;
    if let Some(proto) = Class::<Http2Server>::prototype(ctx)? {
        let define_prop: Function = ctx.eval(
            "(function (proto, key, fn) { Object.defineProperty(proto, key, { value: fn, configurable: true }); })",
        )?;
        let _: Value = define_prop.call((proto, WRAP_KEY, wrap_fn))?;
    }
    Ok(())
}

pub fn wrap_request_response<'js>(
    ctx: &Ctx<'js>,
    req_stream: Class<'js, Http2Stream<'js>>,
    options: Option<Object<'js>>,
    receiver: Object<'js>,
) -> Result<()> {
    let proto = Class::<Http2Server>::prototype(ctx)?
        .ok_or_else(|| Exception::throw_type(ctx, "Http2Server prototype missing"))?;
    let wrap_fn: Function = proto.get(WRAP_KEY)?;
    wrap_fn.call((rquickjs::prelude::This(receiver), req_stream, options))
}

pub fn perform_server_handshake<'js>(
    ctx: Ctx<'js>,
    socket: Value<'js>,
    options: Opt<Value<'js>>,
    listener: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    let session = crate::server::perform_server_handshake_impl(ctx, socket, options, listener)?;
    Ok(session.into_value())
}
