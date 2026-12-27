(function install({ ReadableStream, WritableStream, TransformStream }, transform, clone, closed, controller) {
  for (const prototype of [ReadableStream.prototype, WritableStream.prototype]) {
    Object.defineProperties(prototype, {
      [Symbol.for("nodejs.webstream.isClosedPromise")]: {
        configurable: true,
        get() {
          return { promise: closed(this) };
        },
      },
      [Symbol.for("nodejs.webstream.controllerErrorFunction")]: {
        configurable: true,
        value(reason) {
          controller(this).error(reason);
        },
      },
    });
  }
  const slots = new WeakMap();
  const reader = Function.call.bind(ReadableStream.prototype.getReader);
  const writer = Function.call.bind(WritableStream.prototype.getWriter);
  const endpoint = (key) => Function.call.bind(Object.getOwnPropertyDescriptor(TransformStream.prototype, key).get);
  const readable = endpoint("readable"),
    writable = endpoint("writable");

  // The source lock is acquired only at commit, after every getter and
  // transfer-list validation has succeeded. Zero HWM prevents eager pulls.
  function create(kind, port) {
    const slot = { kind, call: port ? remote(port) : null };
    const input =
      kind !== "writable" &&
      new ReadableStream(
        {
          async pull(controller) {
            const { value, done } = await slot.call("read");
            if (done) controller.close();
            else controller.enqueue(value);
          },
          cancel(reason) {
            return slot.call("cancel", reason);
          },
        },
        { highWaterMark: 0 }
      );
    const output =
      kind !== "readable" &&
      new WritableStream({
        write(value) {
          return slot.call("write", value);
        },
        close() {
          return slot.call("close");
        },
        abort(reason) {
          return slot.call("abort", reason);
        },
      });
    const target = input && output ? transform(input, output) : input || output;
    slots.set(target, slot);
    return target;
  }

  function commit(source, target) {
    const slot = slots.get(target);
    const both = slot.kind === "transform";
    const input = slot.kind !== "writable" && reader(both ? readable(source) : source);
    const output = slot.kind !== "readable" && writer(both ? writable(source) : source);
    // Errors propagate through the read/write operation, never twice through
    // the internal reader/writer's closed promise as well.
    if (input) input.closed.catch(() => {});
    if (output) output.closed.catch(() => {});
    slot.call = async (op, arg) => {
      const reading = op === "read" || op === "cancel";
      const handle = reading ? input : output;
      let terminal = op !== "read" && op !== "write";
      try {
        const value = await handle[op](clone(arg));
        if (op === "read") {
          terminal = value.done;
          return clone(value);
        }
      } catch (error) {
        terminal = true;
        throw error;
      } finally {
        if (terminal) handle.releaseLock();
      }
    };
  }

  // Local transfer uses the direct relay above. Only exporting to a
  // different isolate needs a channel. Idle cloned streams are unrefed.
  function exportPort(target) {
    const { MessageChannel } = require("node:worker_threads");
    const { port1, port2 } = new MessageChannel();
    const { call, kind } = slots.get(target);
    let input = kind !== "writable",
      output = kind !== "readable";
    port1.on("message", async ({ id, op, arg }) => {
      const reading = op === "read" || op === "cancel";
      let done = op !== "read" && op !== "write";
      try {
        const value = await call(op, arg);
        if (op === "read") done = value.done;
        port1.postMessage({ id, value });
      } catch (error) {
        done = true;
        port1.postMessage({ id, failed: true, error });
      }
      if (done) {
        if (reading) input = false;
        else output = false;
        if (!input && !output) port1.close();
      }
    });
    port1.unref();
    return port2;
  }

  function remote(port) {
    let sequence = 0,
      closed = false;
    const pending = new Map();
    port.on("message", ({ id, value, failed, error }) => {
      const operation = pending.get(id);
      if (!operation) return;
      pending.delete(id);
      if (!pending.size) port.unref();
      if (failed) operation.reject(error);
      else operation.resolve(value);
    });
    port.on("close", () => {
      closed = true;
      for (const op of pending.values()) op.reject(new TypeError("Stream port closed"));
      pending.clear();
    });
    port.unref();
    return (op, arg) =>
      new Promise((resolve, reject) => {
        if (closed) throw new TypeError("Stream port closed");
        const id = ++sequence;
        port.postMessage({ id, op, arg });
        pending.set(id, { resolve, reject });
        port.ref();
      });
  }
  return { create, commit, exportPort };
});
