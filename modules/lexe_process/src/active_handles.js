// Associate JS owners with native resource IDs. Only the event loop decides
// whether they are referenced. An idle handle can become active again.
(function install(proc, activeIds) {
  const owners = new Map();
  const get = owners.get.bind(owners);
  const set = owners.set.bind(owners);
  const cleanup = new FinalizationRegistry(owners.delete.bind(owners));
  const register = cleanup.register.bind(cleanup);
  const unregister = cleanup.unregister.bind(cleanup);
  const Weak = WeakRef;
  const deref = Function.call.bind(Weak.prototype.deref);
  proc._getActiveHandles = function _getActiveHandles() {
    const ids = activeIds();
    const handles = [];
    for (let i = 0; i < ids.length; i++) {
      const weak = get(ids[i]);
      const owner = weak && deref(weak);
      if (owner) handles[handles.length] = owner;
    }
    return handles;
  };
  return function registerHandle(id, owner) {
    const previous = get(id);
    if (previous) unregister(previous);
    const weak = new Weak(owner);
    set(id, weak);
    register(owner, id, weak);
  };
});
