// Regression suite for async-resource ID isolation across providers.
//
// Background: TickObject / Microtask / Timeout previously each kept an
// independent counter starting at 1, so a microtask and a nextTick could
// both receive ID 1 and clobber each other's entry in the shared async-hooks
// id_map — producing `[["micro","tick"],["tick",null]]` instead of
// `[["micro","micro"],["tick","tick"]]`. These tests pin the fixed behavior
// where every provider draws from one process-wide allocator.
import {
  AsyncLocalStorage,
  AsyncResource,
  createHook,
  executionAsyncId,
  executionAsyncResource,
} from "node:async_hooks";

import { readFile } from "node:fs";

it("destroys completed readFile requests before entering the close callback", async () => {
  const requests: number[] = [];
  const destroyed = new Set<number>();
  const hook = createHook({
    init(id, type) {
      if (type === "FSREQCALLBACK") requests.push(id);
    },
    destroy(id) { destroyed.add(id); },
  }).enable();
  try {
    await new Promise<void>((resolve, reject) => {
      readFile("package.json", error => {
        if (error) return reject(error);
        try {
          expect(requests.length).toBeGreaterThanOrEqual(4);
          expect(requests.at(-1)).toBe(executionAsyncId());
          expect(requests.map(id => destroyed.has(id)))
            .toEqual(requests.map((_, i) => i + 1 < requests.length));
          resolve();
        } catch (err) { reject(err); }
      });
    });
  } finally {
    hook.disable();
  }
});

// Drain all microtasks (queueMicrotask + process.nextTick) and one macrotask
// tick so every scheduled callback has run before assertions.
async function drain(tickMs = 20) {
  await new Promise((resolve) => setTimeout(resolve, tickMs));
}

describe("cross-provider ALS store isolation", () => {
  it("microtask and nextTick keep distinct stores", async () => {
    const als = new AsyncLocalStorage<string>();
    const seen: Record<string, string | undefined> = {};
    als.run("micro", () => {
      queueMicrotask(() => {
        seen.micro = als.getStore();
      });
    });
    als.run("tick", () => {
      process.nextTick(() => {
        seen.tick = als.getStore();
      });
    });
    await drain();
    expect(seen.micro).toBe("micro");
    expect(seen.tick).toBe("tick");
  });

  it("timer and microtask keep distinct stores", async () => {
    const als = new AsyncLocalStorage<string>();
    const seen: Record<string, string | undefined> = {};
    als.run("timer", () => {
      setTimeout(() => {
        seen.timer = als.getStore();
      }, 0);
    });
    als.run("micro", () => {
      queueMicrotask(() => {
        seen.micro = als.getStore();
      });
    });
    await drain();
    expect(seen.timer).toBe("timer");
    expect(seen.micro).toBe("micro");
  });

  it("timer and nextTick keep distinct stores", async () => {
    const als = new AsyncLocalStorage<string>();
    const seen: Record<string, string | undefined> = {};
    als.run("timer", () => {
      setTimeout(() => {
        seen.timer = als.getStore();
      }, 0);
    });
    als.run("tick", () => {
      process.nextTick(() => {
        seen.tick = als.getStore();
      });
    });
    await drain();
    expect(seen.timer).toBe("timer");
    expect(seen.tick).toBe("tick");
  });

  it("repeated scheduling of the same callback keeps distinct stores", async () => {
    const als = new AsyncLocalStorage<string>();
    const seen: (string | undefined)[] = [];
    function cb() {
      seen.push(als.getStore());
    }
    als.run("first", () => queueMicrotask(cb));
    als.run("second", () => queueMicrotask(cb));
    await drain();
    expect(seen).toEqual(["first", "second"]);
  });

  it("different ALS instances do not cross-contaminate", async () => {
    const a = new AsyncLocalStorage<string>();
    const b = new AsyncLocalStorage<number>();
    const seen: Record<string, string | number | undefined> = {};
    a.run("A", () => {
      queueMicrotask(() => {
        seen.a = a.getStore();
      });
    });
    b.run(42, () => {
      process.nextTick(() => {
        seen.b = b.getStore();
      });
    });
    await drain();
    expect(seen.a).toBe("A");
    expect(seen.b).toBe(42);
  });
});

describe("init/before/after/destroy id pairing across providers", () => {
  it("microtask and nextTick get distinct asyncIds with paired lifecycle", async () => {
    const typeById = new Map<number, string>();
    const events: Array<string> = [];
    const hook = createHook({
      init(asyncId, type) {
        if (type === "Microtask" || type === "TickObject") {
          typeById.set(asyncId, type);
          events.push(`${type}:${asyncId}:init`);
        }
      },
      before(asyncId) {
        const type = typeById.get(asyncId);
        if (type) events.push(`${type}:${asyncId}:before`);
      },
      after(asyncId) {
        const type = typeById.get(asyncId);
        if (type) events.push(`${type}:${asyncId}:after`);
      },
      destroy(asyncId) {
        const type = typeById.get(asyncId);
        if (type) events.push(`${type}:${asyncId}:destroy`);
      },
    });
    hook.enable();

    const als = new AsyncLocalStorage<string>();
    await als.run("ctx", async () => {
      queueMicrotask(() => {});
      process.nextTick(() => {});
      await drain();
    });

    hook.disable();

    const ids = Array.from(typeById.keys());
    expect(ids.length).toBe(2);
    // The core bug: two providers must not share the same id.
    expect(ids[0]).not.toBe(ids[1]);
    for (const id of ids) {
      const type = typeById.get(id)!;
      expect(events).toContain(`${type}:${id}:init`);
      expect(events).toContain(`${type}:${id}:before`);
      expect(events).toContain(`${type}:${id}:after`);
      expect(events).toContain(`${type}:${id}:destroy`);
    }
  });

  it("timer and microtask get distinct asyncIds with paired lifecycle", async () => {
    // Capture only the first Timeout and first Microtask so the timer that
    // `drain()` schedules internally is not counted as a third resource.
    let timerId = -1;
    let microId = -1;
    const events: Array<string> = [];
    const record = (label: string, id: number, phase: string) =>
      events.push(`${label}:${id}:${phase}`);
    const hook = createHook({
      init(asyncId, type) {
        if (type === "Timeout" && timerId === -1) {
          timerId = asyncId;
          record("Timeout", asyncId, "init");
        }
        if (type === "Microtask" && microId === -1) {
          microId = asyncId;
          record("Microtask", asyncId, "init");
        }
      },
      before(asyncId) {
        if (asyncId === timerId) record("Timeout", asyncId, "before");
        if (asyncId === microId) record("Microtask", asyncId, "before");
      },
      after(asyncId) {
        if (asyncId === timerId) record("Timeout", asyncId, "after");
        if (asyncId === microId) record("Microtask", asyncId, "after");
      },
      destroy(asyncId) {
        if (asyncId === timerId) record("Timeout", asyncId, "destroy");
        if (asyncId === microId) record("Microtask", asyncId, "destroy");
      },
    });
    hook.enable();

    const als = new AsyncLocalStorage<string>();
    await als.run("ctx", async () => {
      setTimeout(() => {}, 0);
      queueMicrotask(() => {});
      await drain();
    });

    hook.disable();

    expect(timerId).toBeGreaterThan(0);
    expect(microId).toBeGreaterThan(0);
    // The core bug: two providers must not share the same id.
    expect(timerId).not.toBe(microId);
    for (const [label, id] of [
      ["Timeout", timerId],
      ["Microtask", microId],
    ] as const) {
      expect(events).toContain(`${label}:${id}:init`);
      expect(events).toContain(`${label}:${id}:before`);
      expect(events).toContain(`${label}:${id}:after`);
      expect(events).toContain(`${label}:${id}:destroy`);
    }
  });
});

describe("interval self-clear lifecycle", () => {
  // A repeating interval whose callback calls clearInterval(id) must still
  // run After (and pop the async context) before destroy fires. The bug was
  // that clear removed the id_map entry immediately, so After could not find
  // it, pop_async_context() was skipped, and the execution stack leaked at
  // the destroyed interval's context. Node order: init -> before -> after ->
  // destroy.
  it("fires init/before/after/destroy in order when cleared inside its callback", async () => {
    const events: Array<string> = [];
    let intervalId = -1;
    const hook = createHook({
      init(asyncId, type) {
        if (type === "Timeout" && intervalId === -1) {
          intervalId = asyncId;
          events.push("init");
        }
      },
      before(asyncId) {
        if (asyncId === intervalId) events.push("before");
      },
      after(asyncId) {
        if (asyncId === intervalId) events.push("after");
      },
      destroy(asyncId) {
        if (asyncId === intervalId) events.push("destroy");
      },
    });
    hook.enable();

    const als = new AsyncLocalStorage<string>();
    await als.run("ctx", async () => {
      const id = setInterval(() => {
        events.push("callback");
        clearInterval(id);
      }, 1);
      await drain(40);
    });

    hook.disable();
    expect(events).toEqual(["init", "before", "callback", "after", "destroy"]);
  });

  it("restores executionAsyncId off the interval context after a self-clear", async () => {
    let beforeId = -1;
    let intervalId = -1;
    const hook = createHook({
      init(asyncId, type) {
        if (type === "Timeout" && intervalId === -1) intervalId = asyncId;
      },
      before(asyncId) {
        if (asyncId === intervalId) beforeId = executionAsyncId();
      },
    });
    hook.enable();

    const parent = new AsyncResource("PARENT");
    await parent.runInAsyncScope(async () => {
      const id = setInterval(() => {
        clearInterval(id);
      }, 1);
      await drain(40);
      // Without the fix the context stack leaked at the interval's id, so
      // executionAsyncId() stayed equal to intervalId. (It is not asserted
      // to equal the parent id here because `await` itself resumes in the
      // awaited promise's reaction context.)
      expect(executionAsyncId()).not.toBe(intervalId);
    });

    hook.disable();
    expect(intervalId).toBeGreaterThan(0);
    // During Before the execution context was the interval's, not the parent.
    expect(beforeId).toBe(intervalId);
  });

  it("ALS store does not leak to the outer scope after a self-clear", async () => {
    const als = new AsyncLocalStorage<string>();
    let storeDuringCallback: string | undefined;
    await als.run("inner", async () => {
      const id = setInterval(() => {
        storeDuringCallback = als.getStore();
        clearInterval(id);
      }, 1);
      await drain(40);
    });
    expect(storeDuringCallback).toBe("inner");
    // A leaked context stack would leave the store stuck at "inner".
    expect(als.getStore()).toBeUndefined();
  });
});

describe("async provider identity", () => {
  it("keeps the spawn context through pipe closure without dispatching PROCESSWRAP twice", async () => {
    const { spawn } = await import("node:child_process");
    const als = new AsyncLocalStorage<string>();
    const events: string[] = [];
    const calls = new Map<number, number>();
    let processId = -1;
    const hook = createHook({
      init(id, type) {
        if (type === "PROCESSWRAP") processId = id;
        if (type === "PIPEWRAP") calls.set(id, 0);
      },
      before(id) {
        if (id === processId) events.push("before");
        if (calls.has(id)) calls.set(id, calls.get(id)! + 1);
      },
      after(id) { if (id === processId) events.push("after"); },
    }).enable();
    try {
      await new Promise<void>((resolve, reject) => {
        als.run("spawn", () => {
          const child = spawn(process.execPath, ["--version"]);
          child.once("error", reject);
          child.once("exit", () => events.push("exit:" + als.getStore()));
          child.once("close", () => {
            events.push("close:" + als.getStore());
            resolve();
          });
        });
      });
    } finally {
      hook.disable();
    }
    expect(events).toEqual(["before", "exit:spawn", "after", "close:spawn"]);
    const [input, output, error] = [...calls.values()];
    expect(input).toBe(1);
    expect(output).toBeGreaterThanOrEqual(3);
    expect(error).toBe(2);
  });

  it("reports the same handle in init and the callback, including a cancelled immediate", async () => {
    const resources = new Map<number, object>();
    const destroyed: number[] = [];
    const hook = createHook({
      init(id, type, _trigger, value) {
        if (type === "Timeout" || type === "Immediate") resources.set(id, value);
      },
      destroy(id) { if (resources.has(id)) destroyed.push(id); },
    }).enable();
    try {
      const cancelled = setImmediate(() => { throw Error("cancelled immediate ran"); });
      clearImmediate(cancelled);
      const seen: object[] = [];
      const timer = setInterval(() => {
        seen.push(executionAsyncResource());
        clearInterval(timer);
      }, 1);
      await drain();
      expect([...resources.values()].slice(0, 2)).toEqual([cancelled, timer]);
      expect(seen[0]).toBe(timer);
      for (const id of [...resources.keys()].slice(0, 2)) {
        expect(destroyed.filter(value => value === id)).toHaveLength(1);
      }
    } finally {
      hook.disable();
    }
  });

  it("defers hook changes until all nested init calls have returned", () => {
    const events: string[] = [];
    const listener = createHook({
      init(_id, type) {
        if (type !== "nested" && type !== "outer") return;
        events.push(type);
        listener.disable();
        if (type === "outer") new AsyncResource("nested");
      },
    }).enable();
    new AsyncResource("outer");
    new AsyncResource("outer");
    expect(events).toEqual(["outer", "nested"]);
  });

  it("keeps the real chained Promise as the active resource", async () => {
    const p = Promise.resolve();
    let resource: object | undefined;
    const chained = p.then(() => { resource = executionAsyncResource(); });
    const hook = createHook({ before() {} }).enable();
    try {
      await chained;
      expect(resource).toBe(chained);
    } finally {
      hook.disable();
    }
  });
});
