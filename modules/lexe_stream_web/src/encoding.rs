// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use crate::{
    readable::{
        stream::{ReadableStream, ReadableStreamState},
        ReadableStreamControllerClass,
    },
    writable::{WritableStream, WritableStreamState},
};
use rquickjs::{prelude::Func, Class, Ctx, Function, Object, Result, Value};

// Inspect the live stream state without acquiring a reader or writer.
fn stream_state<'js>(ctx: Ctx<'js>, value: Value<'js>) -> Result<Option<Object<'js>>> {
    let fields = Object::new(ctx)?;
    if let Ok(stream) = Class::<ReadableStream>::from_value(&value) {
        let stream = stream.try_borrow()?;
        fields.set("locked", stream.is_readable_stream_locked())?;
        fields.set(
            "state",
            match stream.state {
                ReadableStreamState::Readable => "readable",
                ReadableStreamState::Closed => "closed",
                ReadableStreamState::Errored(_) => "errored",
            },
        )?;
        fields.set(
            "supportsBYOB",
            matches!(
                stream.controller,
                ReadableStreamControllerClass::ReadableStreamByteController(_)
            ),
        )?;
    } else if let Ok(stream) = Class::<WritableStream>::from_value(&value) {
        let stream = stream.try_borrow()?;
        fields.set("locked", stream.is_writable_stream_locked())?;
        fields.set(
            "state",
            match stream.state {
                WritableStreamState::Writable => "writable",
                WritableStreamState::Closed => "closed",
                WritableStreamState::Erroring(_) => "erroring",
                WritableStreamState::Errored(_) => "errored",
            },
        )?;
    } else {
        return Ok(None);
    }
    Ok(Some(fields))
}

pub fn define_text_encoding_constructors(ctx: &Ctx<'_>) -> Result<()> {
    lexe_util::define_text_encoding_constructors(ctx)
}

pub fn install_encoding_streams(ctx: &Ctx<'_>) -> Result<()> {
    define_text_encoding_constructors(ctx)?;

    let globals = ctx.globals();
    if globals.contains_key("TextEncoderStream")? {
        return Ok(());
    }

    let install: Function = ctx.eval(
        r#"(function (state) {
  const custom = Symbol.for("nodejs.util.inspect.custom");
  function invalid(name) {
    throw Object.assign(new TypeError("Value of this must be of type " + name), {
      code: "ERR_INVALID_THIS"
    });
  }
  function format(name, fields, depth, options, inspect) {
    if (typeof depth === "number" && depth < 0) return "[" + name + "]";
    return name + " " + (inspect ?? require("node:util").inspect)(fields, {
      ...options, depth
    });
  }
  for (const ctor of [ReadableStream, WritableStream]) {
    Object.defineProperty(ctor.prototype, custom, {
      configurable: true, writable: true,
      value(depth, options, inspect) {
        const fields = state(this);
        if (!fields) invalid(ctor.name);
        return format(ctor.name, fields, depth, options, inspect);
      }
    });
  }
  class TextEncoderStream {
    [custom](depth, options, inspect) {
      if (typeof this !== "object" || !this || !(#transform in this)) invalid("TextEncoderStream");
      const { encoding, readable, writable } = this;
      return format("TextEncoderStream", { encoding, readable, writable }, depth, options, inspect);
    }
    #pendingHighSurrogate = null;
    #handle;
    #transform;

    constructor() {
      this.#handle = new TextEncoder();
      this.#transform = new TransformStream({
        transform: (chunk, controller) => {
          chunk = String(chunk);
          let finalChunk = "";
          for (let i = 0; i < chunk.length; i++) {
            const item = chunk[i];
            const codeUnit = item.charCodeAt(0);
            if (this.#pendingHighSurrogate !== null) {
              const highSurrogate = this.#pendingHighSurrogate;
              this.#pendingHighSurrogate = null;
              if (codeUnit >= 0xdc00 && codeUnit <= 0xdfff) {
                finalChunk += highSurrogate + item;
                continue;
              }
              finalChunk += "\uFFFD";
            }
            if (codeUnit >= 0xd800 && codeUnit <= 0xdbff) {
              this.#pendingHighSurrogate = item;
              continue;
            }
            if (codeUnit >= 0xdc00 && codeUnit <= 0xdfff) {
              finalChunk += "\uFFFD";
              continue;
            }
            finalChunk += item;
          }
          if (finalChunk) {
            controller.enqueue(this.#handle.encode(finalChunk));
          }
        },
        flush: (controller) => {
          if (this.#pendingHighSurrogate !== null) {
            controller.enqueue(new Uint8Array([0xef, 0xbf, 0xbd]));
          }
        },
      });
    }

    get encoding() {
      return this.#handle.encoding;
    }

    get readable() {
      return this.#transform.readable;
    }

    get writable() {
      return this.#transform.writable;
    }
  }

  class TextDecoderStream {
    [custom](depth, options, inspect) {
      if (typeof this !== "object" || !this || !(#transform in this)) invalid("TextDecoderStream");
      const { encoding, fatal, ignoreBOM, readable, writable } = this;
      return format("TextDecoderStream", { encoding, fatal, ignoreBOM, readable, writable }, depth, options, inspect);
    }
    #handle;
    #transform;

    constructor(encoding = "utf-8", options = {}) {
      this.#handle = new TextDecoder(encoding, options);
      this.#transform = new TransformStream({
        transform: (chunk, controller) => {
          if (chunk === undefined) {
            throw new TypeError("chunk must not be undefined");
          }
          const value = this.#handle.decode(chunk, { stream: true });
          if (value) controller.enqueue(value);
        },
        flush: (controller) => {
          const value = this.#handle.decode();
          if (value) controller.enqueue(value);
          controller.terminate();
        },
      });
    }

    get encoding() {
      return this.#handle.encoding;
    }

    get fatal() {
      return this.#handle.fatal;
    }

    get ignoreBOM() {
      return this.#handle.ignoreBOM;
    }

    get readable() {
      return this.#transform.readable;
    }

    get writable() {
      return this.#transform.writable;
    }
  }

  return { TextEncoderStream, TextDecoderStream };
})"#,
    )?;
    let module_value: Value = install.call((Func::from(stream_state),))?;
    let module = module_value.as_object().expect("encoding streams module");
    let encoder_stream: Value = module.get("TextEncoderStream")?;
    let decoder_stream: Value = module.get("TextDecoderStream")?;

    globals.set("TextEncoderStream", encoder_stream)?;
    globals.set("TextDecoderStream", decoder_stream)?;

    Ok(())
}
