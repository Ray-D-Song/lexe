(record => class GCProfiler {
  #profile;
  start() {
    this.#profile ??= { version: 1, startTime: Date.now(), stop: record() };
  }

  stop() {
    if (!this.#profile) return;
    const { version, startTime, stop } = this.#profile;
    this.#profile = undefined;
    const endTime = Date.now();
    const { limit, events } = JSON.parse(stop());

    // QuickJS uses a single allocator. Expose only the counters available at
    // a collection boundary, without attributing bytes to V8 generations.
    let peak = 0;
    function sample([bytes, used, externalMemory, totalHeapSizeExecutable]) {
      peak = Math.max(peak, bytes);
      const available = Math.max(0, limit - used);
      return {
        heapStatistics: {
          totalHeapSize: bytes, usedHeapSize: used, totalPhysicalSize: bytes,
          externalMemory, totalHeapSizeExecutable, peakMallocedMemory: peak,
          totalGlobalHandlesSize: 0, usedGlobalHandlesSize: 0,
          mallocedMemory: bytes, heapSizeLimit: limit, totalAvailableSize: available,
        },
        heapSpaceStatistics: [{
          spaceName: "quickjs", spaceSize: bytes, spaceUsedSize: used,
          spaceAvailableSize: available, physicalSpaceSize: bytes,
        }],
      };
    }
    const statistics = events.map(([before, after, duration]) => ({
      gcType: "CycleCollection",
      beforeGC: sample(before),
      cost: duration / 1000,
      afterGC: sample(after),
    }));
    return { version, startTime, statistics, endTime };
  }
})
