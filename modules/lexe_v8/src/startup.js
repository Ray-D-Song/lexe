// Registration is available only inside the CLI's snapshot builder.
(() => {
  function state(callback) {
    const current = process[Symbol.for("lexe.startupSnapshot")];
    if (!current) throw Object.assign(new Error("Operation cannot be invoked when not building startup snapshot"), {
      code: "ERR_NOT_BUILDING_SNAPSHOT",
    });
    if (typeof callback !== "function")
      throw Object.assign(new TypeError('The "callback" argument must be of type function'), { code: "ERR_INVALID_ARG_TYPE" });
    return current;
  }
  return {
    addDeserializeCallback(callback, data) {
      state(callback).deserialize.push([callback, data]);
    },
    addSerializeCallback(callback, data) {
      state(callback).serialize.push([callback, data]);
    },
    setDeserializeMainFunction(callback, data) {
      const current = state(callback);
      if (current.main) throw Object.assign(new Error("The snapshot already has a main function"), {
        code: "ERR_DUPLICATE_STARTUP_SNAPSHOT_MAIN_FUNCTION",
      });
      current.main = [callback, data];
    },
    isBuildingSnapshot() {
      return !!process[Symbol.for("lexe.startupSnapshot")];
    },
  };
})()
