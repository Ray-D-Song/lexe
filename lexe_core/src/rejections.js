// This closure belongs to one runtime. A checkpoint runs only after both
// the microtask and nextTick queues have drained, before the next timer.
(function (enqueue) {
  const arrayFrom = Array.from;
  const pending = new Map();
  const reported = new WeakSet();
  const fatal = Symbol.for("lexe.fatalException");
  let scheduled = false;
  let evaluating = 0;
  function fail(error, origin) {
    if (globalThis.process?.[fatal]) return process[fatal](error, origin);
    console.error(error);
    if (globalThis.process) process.exitCode = 1;
  }
  function flush() {
    scheduled = false;
    // Do not iterate or destructure arrays through user-editable iterators.
    const batch = arrayFrom(pending);
    for (let i = 0; i < batch.length; i++) {
      const promise = batch[i][0];
      const reason = batch[i][1];
      if (!pending.delete(promise)) continue;
      reported.add(promise);
      try {
        if (globalThis.process?.emit("unhandledRejection", reason, promise)) continue;
      } catch (error) {
        fail(error, "uncaughtException");
        return;
      }
      fail(reason, "unhandledRejection");
    }
  }
  return {
    track(promise, reason, handled) {
      if (handled) {
        pending.delete(promise);
        if (reported.delete(promise)) {
          enqueue(() => globalThis.process?.emit("rejectionHandled", promise));
        }
        return;
      }
      pending.set(promise, reason);
      if (!scheduled) {
        scheduled = true;
        enqueue(flush);
      }
    },
    entry(promise) {
      evaluating++;
      promise.then(
        () => { evaluating--; },
        error => {
          evaluating--;
          fail(error, "unhandledRejection");
        }
      );
    },
    entryPending() { return evaluating > 0; },
  };
})
