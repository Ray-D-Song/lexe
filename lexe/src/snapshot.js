// User startup snapshots are executable programs. Compile the builder as a
// function on both paths, but only run it when creating a snapshot.
(function (filename, source, withCodec, serialized, write) {
  const vm = require("node:vm");
  const path = require("node:path");
  const { isBuiltin } = require("node:module");
  const builder = vm.compileFunction(
    source.replace(/^#![^\n]*/, line => "//" + line.slice(2)),
    ["require", "__filename", "__dirname", "module", "exports"],
    { filename }
  );
  const building = serialized === null;
  const modules = new Map();
  const external = new Map();
  const native = new Map();
  const tracked = new Map();
  const key = Symbol.for("lexe.startupSnapshot");
  const root = globalThis;
  const descriptors = Object.getOwnPropertyDescriptors;
  const define = Object.defineProperty;

  // Intrinsics and modules refer to the live runtime. Never serialize the
  // building process's environment, file descriptors or native handles.
  function index(value, name, depth = 0) {
    if (value == null || external.has(value)) return;
    if (!["object", "function", "symbol"].includes(typeof value)) return;
    external.set(value, name);
    native.set(name, value);
    if (depth && typeof value !== "symbol") {
      const own = descriptors(value);
      for (const k of Object.keys(own)) {
        const id = name + "/" + k.replaceAll("~", "~0").replaceAll("/", "~1");
        const d = own[k];
        if ("value" in d) index(d.value, id, depth - 1);
        else {
          index(d.get, id + "/~get");
          index(d.set, id + "/~set");
        }
      }
    }
  }
  function track(obj) {
    if (building && !tracked.has(obj)) tracked.set(obj, descriptors(obj));
  }
  function load(id) {
    if (typeof id !== "string" || !isBuiltin(id))
      throw Object.assign(new Error("Cannot load external module while building a startup snapshot: " + id), {
        code: "ERR_UNKNOWN_BUILTIN_MODULE",
      });
    if (modules.has(id)) return modules.get(id);
    // Loading a builtin can install lazy globals of its own. They will be
    // installed again by the same require on the target runtime.
    const before = building && descriptors(root);
    const mod = require(id);
    if (before) {
      const baseline = tracked.get(root);
      const after = descriptors(root);
      for (const name of Reflect.ownKeys(after)) {
        if (!Object.hasOwn(before, name)) baseline[name] = after[name];
      }
    }
    modules.set(id, mod);
    index(mod, "module:" + id, 2);
    track(mod);
    return mod;
  }
  index(root, "global");
  index(process, "process");
  index(load, "require");
  index(Buffer, "Buffer", 2);
  for (const [name, d] of Object.entries(descriptors(root))) {
    if ("value" in d) index(d.value, "global:" + name, 2);
  }
  index(Object.getPrototypeOf(async function () {}), "asyncFunction");
  index(Object.getPrototypeOf(function* () {}), "generatorFunction");
  index(Object.getPrototypeOf(async function* () {}), "asyncGeneratorFunction");

  function capture(codec, state) {
    const seen = new Map();
    const queue = [];
    const nodes = [];
    const cells = [];
    const weak = [];
    function ref(v) {
      if (v === undefined) return ["u"];
      if (typeof v === "bigint") return ["b", String(v)];
      if (typeof v === "number" && (!Number.isFinite(v) || Object.is(v, -0))) return ["n", Object.is(v, -0) ? "-0" : String(v)];
      if (v === null || (typeof v !== "object" && typeof v !== "function" && typeof v !== "symbol")) return v;
      if (external.has(v)) return ["x", external.get(v)];
      if (!seen.has(v)) {
        seen.set(v, queue.length);
        queue.push(v);
      }
      return ["r", seen.get(v)];
    }
    function prop(name, d) {
      const flags = (d.enumerable ? 1 : 0) | (d.configurable ? 2 : 0) | (d.writable ? 4 : 0);
      return "value" in d
        ? [ref(name), flags, ref(d.value)]
        : [ref(name), flags, ref(d.get), ref(d.set)];
    }
    const changes = [];
    for (const [target, before] of tracked) {
      const after = descriptors(target);
      for (const name of Reflect.ownKeys(after)) {
        if (target === root && (String(name).startsWith("__lexe") || name === Symbol.for("nodejs.util.types"))) continue;
        const a = after[name], b = Object.hasOwn(before, name) && before[name];
        if (b && Object.keys(a).length === Object.keys(b).length &&
            Object.keys(a).every(key => Object.hasOwn(b, key) && Object.is(a[key], b[key]))) continue;
        changes.push([ref(target), prop(name, a)]);
      }
      for (const name of Reflect.ownKeys(before)) {
        if (!Object.hasOwn(after, name)) changes.push([ref(target), [ref(name)]]);
      }
    }
    const net = modules.get("net") ?? modules.get("node:net");
    const dc = modules.get("diagnostics_channel") ?? modules.get("node:diagnostics_channel");
    const subscriptions = ref(dc ? root.__diagnosticsChannelState.snapshotSubscriptions() : []);
    const callbacks = ref(state.deserialize);
    const main = ref(state.main);
    // Breadth first traversal avoids recursion on deep object graphs.
    for (let i = 0; i < queue.length; i++) {
      const obj = queue[i];
      let kind = "object", data;
      if (typeof obj === "symbol") {
        nodes.push(["symbol", [Symbol.keyFor(obj) ?? null, obj.description ?? null]]);
        continue;
      }
      if (typeof obj === "function") {
        const fn = codec(0, obj);
        if (!fn) throw new TypeError("Unsupported startup snapshot function: " + obj.name);
        kind = "function";
        data = [fn[0], fn[1], ref(fn[2])];
        for (let j = 3; j < fn.length; j += 2) {
          const id = fn[j];
          if (id === cells.length) cells.push(ref(fn[j + 1]));
          data.push(id);
        }
      } else if (Array.isArray(obj)) kind = "array";
      else if (obj instanceof Map) {
        kind = "map";
        data = Array.from(obj, ([key, value]) => [ref(key), ref(value)]);
      } else if (obj instanceof Set) {
        kind = "set";
        data = Array.from(obj, ref);
      } else if (obj instanceof Date) {
        kind = "date";
        data = ref(obj.getTime());
      } else if (obj instanceof RegExp) {
        kind = "regexp";
        data = [obj.source, obj.flags];
      } else if (obj instanceof ArrayBuffer) {
        kind = "bytes";
        data = Buffer.from(obj).toString("base64");
      } else if (ArrayBuffer.isView(obj)) {
        kind = "view";
        data = [Buffer.isBuffer(obj) ? "Buffer" : obj.constructor.name, ref(obj.buffer), obj.byteOffset,
          obj instanceof DataView ? obj.byteLength : obj.length];
      } else if (net && obj instanceof net.Server) {
        if (obj.listening) throw new TypeError("Cannot snapshot a listening server");
        kind = "server";
        // Native event listeners are stored outside JS properties. Capture
        // only the configuration of an unbound server, never its descriptor.
        const events = obj.eventNames().map(name => [name, obj.rawListeners(name).map(listener =>
          typeof listener.listener === "function" ? [listener.listener, true] : [listener, false])]);
        data = [ref(events), {
          allowHalfOpen: obj.allowHalfOpen,
          pauseOnConnect: obj.pauseOnConnect,
          noDelay: obj.noDelay,
          keepAlive: obj.keepAlive,
          keepAliveInitialDelay: obj.keepAliveInitialDelay * 1000,
        }];
      } else if (obj instanceof WeakRef) {
        kind = "weak";
        weak.push([i, obj.deref()]);
      } else if (obj instanceof Error) kind = "error";
      else if (obj instanceof WeakSet || obj instanceof WeakMap || obj instanceof Promise)
        throw new TypeError("Unsupported startup snapshot object: " + obj.constructor.name);
      const props = [];
      for (const name of Reflect.ownKeys(obj)) {
        if (kind === "view" && typeof name === "string" && /^(0|[1-9]\d*)$/.test(name)) continue;
        props.push(prop(name, Object.getOwnPropertyDescriptor(obj, name)));
      }
      nodes.push([kind, data, ref(Object.getPrototypeOf(obj)), props, Object.isExtensible(obj)]);
    }
    // A weak edge must not keep its target alive.
    for (const [i, target] of weak) {
      if (seen.has(target) || external.has(target)) nodes[i][1] = ref(target);
    }
    const stackLimit = state.limit === Error.stackTraceLimit ? undefined : Error.stackTraceLimit;
    return JSON.stringify({ modules: [...modules.keys()], changes, main, callbacks, cells, nodes, stackLimit, subscriptions });
  }

  function restore(codec, image) {
    for (const id of image.modules) load(id);
    const objects = [];
    function value(item) {
      if (!Array.isArray(item)) return item;
      const [tag, data] = item;
      if (tag === "u") return undefined;
      if (tag === "b") return BigInt(data);
      if (tag === "n") return Number(data);
      if (tag === "x" && native.has(data)) return native.get(data);
      if (tag === "r" && Number.isInteger(data) && data >= 0 && data < objects.length) return objects[data];
      throw new TypeError("Invalid startup snapshot reference: " + data);
    }
    function property(target, record) {
      const [key, flags, a, b] = record;
      const name = value(key);
      if (record.length === 1) return Reflect.deleteProperty(target, name);
      const options = { enumerable: !!(flags & 1), configurable: !!(flags & 2) };
      if (record.length === 3) Object.assign(options, { value: value(a), writable: !!(flags & 4) });
      else Object.assign(options, { get: value(a), set: value(b) });
      define(target, name, options);
    }
    for (const [kind, data] of image.nodes) {
      switch (kind) {
        case "object": objects.push(Object.create(null)); break;
        case "function": objects.push(codec(1, data[0], data[1], ...data.slice(3))); break;
        case "array": objects.push([]); break;
        case "map": objects.push(new Map()); break;
        case "set": objects.push(new Set()); break;
        case "date": objects.push(new Date(value(data))); break;
        case "regexp": objects.push(new RegExp(...data)); break;
        case "error": objects.push(new Error()); break;
        case "bytes": {
          const b = Buffer.from(data, "base64");
          objects.push(b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength));
          break;
        }
        case "server": objects.push(new (modules.get("net") ?? modules.get("node:net")).Server(data[1])); break;
        case "weak":
        case "view": objects.push(null); break;
        case "symbol": objects.push(data[0] === null ? Symbol(data[1] ?? undefined) : Symbol.for(data[0])); break;
        default: throw new TypeError("Invalid startup snapshot node: " + kind);
      }
    }
    for (let i = 0; i < objects.length; i++) {
      const [kind, data] = image.nodes[i];
      if (kind !== "view") continue;
      const [name, buffer, offset, size] = data;
      const bytes = value(buffer);
      if (!(bytes instanceof ArrayBuffer)) throw new TypeError("Invalid snapshot view");
      if (name === "Buffer") objects[i] = Buffer.from(bytes, offset, size);
      else if (name === "DataView" || root[name]?.BYTES_PER_ELEMENT) objects[i] = new root[name](bytes, offset, size);
      else throw new TypeError("Unsupported snapshot view: " + name);
    }
    for (let i = 0; i < objects.length; i++) {
      const [kind, data] = image.nodes[i];
      if (kind === "weak") objects[i] = new WeakRef(data ? value(data) : {});
    }
    for (let i = 0; i < objects.length; i++) {
      const [kind, data, proto, properties, extensible] = image.nodes[i];
      const obj = objects[i];
      if (kind === "symbol") continue;
      if (kind === "function" && data[2]) codec(3, obj, value(data[2]));
      if (kind === "map") for (const [k, v] of data) obj.set(value(k), value(v));
      if (kind === "set") for (const k of data) obj.add(value(k));
      Object.setPrototypeOf(obj, value(proto));
      for (const desc of properties) property(obj, desc);
      if (!extensible) Object.preventExtensions(obj);
    }
    for (let i = 0; i < objects.length; i++) {
      const [kind, data] = image.nodes[i];
      if (kind !== "server") continue;
      for (const [event, listeners] of value(data[0]))
        for (const [listener, once] of listeners) objects[i][once ? "once" : "on"](event, listener);
    }
    const dc = modules.get("diagnostics_channel") ?? modules.get("node:diagnostics_channel");
    for (const [name, listeners] of value(image.subscriptions))
      for (const listener of listeners) dc.subscribe(name, listener);
    image.cells.forEach((cell, i) => codec(2, i, value(cell)));
    for (const [target, desc] of image.changes) property(value(target), desc);
    if (Object.hasOwn(image, "stackLimit")) Error.stackTraceLimit = image.stackLimit;
    return { callbacks: value(image.callbacks), main: value(image.main) };
  }

  if (building) {
    const state = { serialize: [], deserialize: [], main: null };
    define(process, key, { value: state, configurable: true });
    const limit = state.limit = Error.stackTraceLimit;
    track(root);
    track(Error);
    builder(load, filename, path.dirname(filename));
    process.once("exit", code => {
      if (code || process.exitCode) return;
      try {
        for (const [fn, data] of state.serialize) fn(data);
        if (limit !== Error.stackTraceLimit)
          console.error("Error.stackTraceLimit has been modified by the snapshot builder script. It will be preserved after snapshot deserialization.");
        write(withCodec(builder, false, codec => capture(codec, state)));
      } catch (error) {
        console.error(error);
        process.exitCode = 1;
      }
    });
    return true;
  }
  const { callbacks, main } = withCodec(builder, true, codec => restore(codec, JSON.parse(serialized)));
  for (const [fn, data] of callbacks) fn(data);
  if (!main) return false;
  const [run, data] = main;
  run(data);
  return true;
})
