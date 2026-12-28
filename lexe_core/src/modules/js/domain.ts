// An async callback inherits the active domain at creation time. Outer
// synchronous domains have usually returned by the time the callback runs.
import { createHook } from "node:async_hooks";
import { EventEmitter } from "node:events";

const pending = new WeakMap<Error, Domain[]>();
export let active: Domain | null | undefined = null;
export let _stack: Domain[] = [];

function setStack(next: Domain[], empty: null | undefined = undefined) {
  _stack = next;
  api.active = active = next.at(-1) ?? empty;
}

function associate(target: any, domain: Domain | null) {
  Object.defineProperty(target, "domain", {
    configurable: true,
    writable: true,
    value: domain,
  });
}

function describe(error: any, owner: Domain, thrown: boolean) {
  if (error && typeof error === "object" && Object.isExtensible(error)) {
    associate(error, owner);
    error.domainThrown = thrown;
  }
}

export class Domain extends EventEmitter {
  members: any[] = [];

  constructor() {
    super();
    // A domain created within another domain is not implicitly its member.
    associate(this, null);
    hook.enable();
  }

  enter() {
    const next = _stack.slice();
    next.push(this);
    setStack(next);
  }

  exit() {
    const current = _stack;
    const index = current.lastIndexOf(this);
    if (index !== -1) setStack(current.slice(0, index));
  }

  run<T>(callback: (...args: any[]) => T, ...args: any[]): T {
    return this.#invoke(callback, this, args);
  }

  #invoke(callback: Function, receiver: any, args: any[]) {
    this.enter();
    try {
      const result = Reflect.apply(callback, receiver, args);
      this.exit();
      return result;
    } catch (error) {
      // CommonJS entries may be reported by a later Promise checkpoint.
      // A caller's own try/catch still sees the original synchronous throw.
      if (error instanceof Error) pending.set(error, _stack);
      throw error;
    }
  }

  bind(callback: Function) {
    const domain = this;
    function bound(this: any, ...args: any[]) {
      return domain.#invoke(callback, this, args);
    }
    associate(bound, domain);
    return bound;
  }

  intercept(callback: Function) {
    const domain = this;
    return function (this: any, error: any, ...args: any[]) {
      if (error instanceof Error) {
        describe(error, domain, false);
        if (Object.isExtensible(error)) (error as any).domainBound = callback;
        domain.emit("error", error);
      } else {
        return domain.#invoke(callback, this, args);
      }
    };
  }

  add(member: any) {
    if (member === this || member.domain === this) return;
    for (let parent: any = this; parent; parent = parent.domain) if (member === parent) return;
    member.domain?.remove(member);
    associate(member, this);
    this.members.push(member);
  }

  remove(member: any) {
    if (member.domain === this) associate(member, null);
    const index = this.members.indexOf(member);
    if (index !== -1) this.members.splice(index, 1);
  }

  _emitError(emitter: EventEmitter, error: any) {
    if (!error) {
      error = Object.assign(new Error("Unhandled error."), { code: "ERR_UNHANDLED_ERROR" });
    }
    describe(error, this, false);
    if (error && typeof error === "object" && Object.isExtensible(error)) error.domainEmitter = emitter;
    const original = _stack;
    const outer = active;
    let end = original.length;
    while (end && original[end - 1] === outer) end--;
    setStack(original.slice(0, end), null);
    this.emit("error", error);
    _stack = original;
    api.active = active = outer;
    return false;
  }
}

Object.defineProperty(Domain.prototype, "members", {
  value: undefined, enumerable: true, configurable: true, writable: true,
});
for (const name of ["add", "bind", "enter", "exit", "intercept", "remove", "run"]) {
  Object.defineProperty(Domain.prototype, name, { enumerable: true });
}

export function create() {
  return new Domain();
}
export const createDomain = create;

function handle(error: any) {
  if (error instanceof Error && pending.has(error)) {
    setStack(pending.get(error)!);
    pending.delete(error);
  }
  for (let owner = _stack.at(-1); owner; owner = _stack.at(-1)) {
    do {
      owner.exit();
    } while (_stack.at(-1) === owner);
    if (!owner.listenerCount("error")) continue;
    describe(error, owner, true);
    try {
      const caught = owner.emit("error", error);
      setStack([], null);
      return caught;
    } catch (next) {
      if (!_stack.length) throw next;
      error = next;
    }
  }
  setStack([], null);
  return false;
}

(process as any)[Symbol.for("lexe.checkDomain")]?.();
const loadedAt = new Error("domain loaded here").stack;
process.setUncaughtExceptionCaptureCallback = function () {
  const error = Object.assign(
    new Error(
      "The `domain` module is in use, which is mutually exclusive with calling process.setUncaughtExceptionCaptureCallback()"
    ),
    { code: "ERR_DOMAIN_CANNOT_SET_UNCAUGHT_EXCEPTION_CAPTURE" }
  );
  error.stack += "\n" + "-".repeat(40) + "\n" + loadedAt;
  throw error;
};
process.hasUncaughtExceptionCaptureCallback = () => _stack.some((owner) => owner.listenerCount("error") > 0);

Object.defineProperty(process, Symbol.for("lexe.domain.error"), { value: handle });
Object.defineProperty(process, "domain", {
  configurable: true,
  enumerable: true,
  get() {
    return active;
  },
  set(value) {
    api.active = active = value;
  },
});
(EventEmitter as any).usingDomains = true;

const owners = new Map<number, WeakRef<Domain>>();
const hook = createHook({
  init(id, _type, _trigger, resource) {
    if (!active) return;
    owners.set(id, new WeakRef(active));
    // Retain the domain by async ID for foreign realms without making a
    // host object visible to their promises.
    if ((_type !== "PROMISE" || resource instanceof Promise) && resource && Object.isExtensible(resource)) {
      associate(resource, active);
    }
  },
  before(id) {
    owners.get(id)?.deref()?.enter();
  },
  after(id) {
    owners.get(id)?.deref()?.exit();
  },
  destroy(id) {
    owners.delete(id);
  },
});

const api = {
  Domain,
  create,
  createDomain,
  active: active as Domain | null | undefined,
  get _stack() {
    return _stack;
  },
};
export default api;
