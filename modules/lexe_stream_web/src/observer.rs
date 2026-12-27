//! Node's stream.finished and addAbortSignal observe a Web Stream without
//! acquiring its reader/writer lock. Allocate a promise only on first use.
use crate::{
    readable::stream::{ReadableStream, ReadableStreamState as Read},
    utils::promise::ResolveablePromise,
    writable::{WritableStream, WritableStreamState as Write},
};
use rquickjs::{Class, Ctx, IntoJs, Promise, Result, Value};

pub(super) fn closed<'js>(ctx: Ctx<'js>, stream: Value<'js>) -> Result<Promise<'js>> {
    if let Ok(input) = Class::<ReadableStream>::from_value(&stream) {
        let mut input = input.try_borrow_mut()?;
        if let Some(observer) = &input.completion {
            return Ok(observer.promise.clone());
        }
        let observer = ResolveablePromise::new(&ctx)?;
        observer.set_is_handled()?;
        match &input.state {
            Read::Closed => observer.resolve_undefined()?,
            Read::Errored(error) => observer.reject(error.clone())?,
            Read::Readable => {},
        }
        let promise = observer.promise.clone();
        input.completion = Some(observer);
        return Ok(promise);
    }
    let output = Class::<WritableStream>::from_value(&stream)?;
    let mut output = output.try_borrow_mut()?;
    if let Some(observer) = &output.completion {
        return Ok(observer.promise.clone());
    }
    let observer = ResolveablePromise::new(&ctx)?;
    observer.set_is_handled()?;
    match &output.state {
        Write::Closed => observer.resolve_undefined()?,
        Write::Errored(error) => observer.reject(error.clone())?,
        Write::Writable | Write::Erroring(_) => {},
    }
    let promise = observer.promise.clone();
    output.completion = Some(observer);
    Ok(promise)
}

pub(super) fn controller<'js>(ctx: Ctx<'js>, stream: Value<'js>) -> Result<Value<'js>> {
    if let Ok(input) = Class::<ReadableStream>::from_value(&stream) {
        return input.try_borrow()?.controller.clone().into_js(&ctx);
    }
    let output = Class::<WritableStream>::from_value(&stream)?;
    let controller = output.try_borrow()?.controller.clone();
    controller.into_js(&ctx)
}
