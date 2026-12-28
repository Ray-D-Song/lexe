# Vendored rquickjs-sys (Lexe patch)

This is rquickjs-sys 0.12.1 with QuickJS patches so `AsyncLocalStorage` can
propagate across `await` / `.then()` and so `ArrayBuffer.transfer` / detach
does not double-free.

Vendored QuickJS baseline: `04e27345bd12e1d9b1eb68d76805126313998`
(document as tracked by this Lexe tree).

## Patch summary

### 1. Promise reaction BEFORE/AFTER identity

Upstream QuickJS only fired `JS_PROMISE_HOOK_BEFORE` / `AFTER` for thenable
resolution jobs. Lexe also wraps normal promise reaction jobs (including
`await` and `.then()`).

**Critical:** BEFORE/AFTER use the **reaction async resource**, not the source
Promise:

- Ordinary `promise.then()`: the resource is the **result Promise** (from the
  capability resolve function).
- `await` / async generator (undefined capability): a **hidden hook Promise**
  is created at schedule time with `parent_promise = source`, so INIT can
  inherit ALS store from the awaiting context; the user-visible Promise identity
  from `Promise.resolve` is unchanged (no forced await wrapper).

`JSPromiseReactionData` holds `hook_promise` (GC-marked/freed with the
reaction). Fulfill and reject reactions share the same resource (separate
refs).

The interpreter consumes the promise used to execute a synchronous JS module
body. That promise is marked internal at construction. Synchronous builtin
`require()` also avoids creating an outer evaluation promise. User promises
created by module code retain their hooks, including when a hook itself loads
a builtin. Both synchronous and asynchronous evaluation share the failure
unwind path for the modules on the evaluation stack.

### 2. ArrayBuffer detach (quickjs-ng style)

In `JS_DetachArrayBuffer`, after calling `free_func` on the backing store,
clear `free_func` and `opaque` to `NULL` so the ArrayBuffer finalizer does not
release the same backing store again after `transfer` / detach.

Also exposes `JS_IsNonDetachableArrayBuffer`, `JS_SetNonDetachableArrayBuffer`
(blocking JS `ArrayBuffer.prototype.transfer*` while allowing internal host
`JS_DetachArrayBuffer`, used for `WebAssembly.Memory.buffer`), and
`JS_IsSharedArrayBuffer`.

### 3. `JS_SetGCHook` prologue/epilogue notifications

`JS_SetGCHook(rt, gc_hook, opaque)` exposes phase `0` (before) / `1` (after)
notifications around `JS_RunGC(rt)` (distinguishing allocation-triggered GCs
from forced calls via `flags`), used by `node:perf_hooks` GC observers.

### 4. `node:vm` context, module, microtask, and dynamic import hooks

- `JS_SetCodegenFromStrings` / `JS_EvalObject`: per-context toggle for `codeGeneration: { strings: false }` (via static `js_throw_eval_error`).
- `JS_SetGlobalObject` plus exotic `global_obj` handling in `JS_CheckDefineGlobalVar`, `JS_DefineGlobalVar`, and `JS_DefineGlobalFunction` for live contextified `Proxy` globals (using `JS_PROP_CONFIGURABLE` on exotic globals to match V8/Node descriptors), plus fixing the `js_proxy_define_property` ES2020 writable invariant check (`!(flags & JS_PROP_WRITABLE)`).
- `build.rs` emits `cargo:rerun-if-changed=quickjs` and `cargo:rerun-if-changed=quickjs.bind.h`.
- `JS_ExecutePendingJobForContext`: drains microtasks strictly belonging to one `JSContext` (`microtaskMode: "afterEvaluate"`).
- `JS_DiscardPendingJobsForContext` cancels jobs left in that context when a VM interrupt stops the microtask drain. Jobs in the caller and other contexts stay queued.
- A terminating worker drops queued jobs in all its realms. A VM timeout still applies only to the interrupted evaluation.
- Direct eval inherits its caller's filename for dynamic imports. When a typeless module re-enters synchronous require during resolution, the outer loader finishes linking its graph before validating circular exports.
- `JS_SetTickHandler` samples the innermost interpreted function at interrupt polling points. It uses the runtime monotonic clock and does not replace the worker or VM interrupt handler. The runtime owns the callback state. `JS_SetMathRandomSeed` seeds only the realm's `Math.random` generator.
- `JS_SetModuleSourceLoader` enables source-phase imports. The resolver is shared with evaluation, but each phase has its own module entry and source imports do not link Wasm dependencies. Bytecode format 28 adds the phase to module requests and appends the dynamic source opcode. Format 27 is read as evaluation only. Format 29 records display URLs separately from loader referrers. The reader accepts formats 27 through 29. `JS_SetNextModuleURL` applies to the next module compilation.
- `JS_SetDynamicImportHook`: intercepts `js_dynamic_import` for `importModuleDynamically` callbacks and can select the default loader context within the same runtime. Returning `JS_UNINITIALIZED` preserves the original referrer, attributes and caller promise.
- `JS_EVAL_FLAG_NO_RESOLVE`, `JS_READ_OBJ_NO_RESOLVE`, `JS_ValueToModule`, `JS_GetModuleReqCount`, `JS_GetModuleReqName`, `JS_GetModuleReqAttributes`, `JS_SetModuleReqModule`, `JS_SetModuleResolved`, `JS_VmLinkModule`, `JS_VmEvaluateModule`, `JS_GetModuleStatus`, `JS_GetModuleEvalException`, and `JS_ModuleHasTLA` for `vm.SourceTextModule` and `vm.SyntheticModule`.

- `JS_RequireModule` can provide a separate live namespace for CommonJS callers when an ESM default needs the `__esModule` marker. Both namespaces reference the original export cells. The original namespace stays visible to `import()`.
- `JS_VmOwnSyntheticModule` transfers a synthetic definition from the context's host-module list to a GC-traced owner. `JS_SetModuleReqModule` retains that owner for synthetic dependencies because the native request entry contains a raw module pointer.

### 5. Lifetime and diagnostic behavior

- Finalization registry unregister tokens are weak. The engine unlinks target and token records separately, including when the same object fills both roles or cleanup is already pending.
- A bounded heap can trigger collection earlier as available space shrinks. The normal allocation threshold still applies to unlimited runtimes. Timing hooks run before and after the collector's traversal.
- Structured clone reads boxed primitives and identifies non-serializable native objects by class ID. Getter-only assignment diagnostics can use a native prototype's data tag without running JavaScript.
- `Error.captureStackTrace()` preserves the error heading after all frames have been filtered. Rethrowing a formatted error does not invoke a custom formatter a second time.
- `JS_RecordHostErrorStack` preserves a host-generated error stack for the first async rethrow. QuickJS appends the awaiting frame only if the original stack string is still installed. It leaves user replacements and accessors alone.
- The diagnostic syntax enabled by `--allow-natives-syntax` recognizes only `%IsSmi`, `%HaveSameMap`, `%DebugPrint` and `%CollectGarbage`. The map comparison uses native QuickJS shape identity. The printer reports class or tag and layout metadata without walking properties. The collector runs the QuickJS cycle collector.
- The outer entry sets the native stack boundary. Re-entry through a Rust callback cannot reset it while JS frames are active. When indexed prototype properties force the recursive JSON serializer, nesting is also capped at 6,144.
- `JS_EnterHostFrame` and `JS_LeaveHostFrame` link synchronous loader frames. The caller owns the frame and strings, keeps them alive throughout the call and removes the frame on every return path. `JS_GetThrowSite` reports the last throw independently of stack formatting. `JS_GetCallSites` returns original coordinates for `util.getCallSites`.
- Stack capture follows unique pending await reactions and records `Promise.all` indices without retaining a promise graph. Debugger statements use a special-object operand to dispatch source locations to the host. No new opcode numbers are required.
- `JS_MarkIntrinsic` marks the installer’s nested bytecode and discards its source text. `JS_SetIntrinsicConstructors` registers a private, per-realm table for cross-realm prototype fallback. `JS_IsDetachedBufferSource` checks backing storage without evaluating JavaScript getters.

### 6. Historical note

An earlier Lexe approach forced a wrapper Promise on every `await`. That was
removed in favor of reaction-resource hooks, which also cover plain `.then()`
used by React/Next.

Wired via workspace `[patch.crates-io]` in the root `Cargo.toml`.
