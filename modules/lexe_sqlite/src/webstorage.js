// Node 24's Web Storage schema uses UTF-16LE blobs. Quota accounting and
// each corresponding change are atomic, including across worker connections.
(function installWebStorage(open, filename) {
  "use strict";
  const state = new WeakMap();
  const schema = `
    PRAGMA busy_timeout = 3000;
    PRAGMA encoding = 'UTF-16le';
    BEGIN IMMEDIATE;
    CREATE TABLE IF NOT EXISTS nodejs_webstorage(
      key BLOB PRIMARY KEY NOT NULL, value BLOB NOT NULL
    ) STRICT;
    CREATE TABLE IF NOT EXISTS nodejs_webstorage_state(
      max_size INTEGER NOT NULL DEFAULT 10485760,
      total_size INTEGER NOT NULL,
      schema_version INTEGER NOT NULL DEFAULT 0,
      single_row_ INTEGER PRIMARY KEY DEFAULT 1 CHECK(single_row_ = 1)
    ) STRICT;
    INSERT OR IGNORE INTO nodejs_webstorage_state(single_row_, total_size) VALUES (1, 0);
    ${["insert", "update", "delete"]
      .map((op) => {
        const increase = op === "delete" ? "0" : "length(NEW.key) + length(NEW.value)";
        const decrease = op === "insert" ? "0" : "length(OLD.key) + length(OLD.value)";
        return `CREATE TRIGGER IF NOT EXISTS nodejs_quota_${op}
        AFTER ${op} ON nodejs_webstorage BEGIN
          UPDATE nodejs_webstorage_state SET total_size = total_size + (${increase}) - (${decrease});
          SELECT RAISE(ABORT, 'QuotaExceeded') WHERE EXISTS (
            SELECT 1 FROM nodejs_webstorage_state WHERE total_size > max_size
          );
        END;`;
      })
      .join("\n")}
    COMMIT;`;

  function query(self, method, count, required, sql) {
    const store = state.get(self);
    if (!store) throw new TypeError("Illegal invocation");
    if (count < required) {
      throw new TypeError(
        `Failed to execute '${method}' on 'Storage': ${required} argument${required === 1 ? "" : "s"} required`
      );
    }
    if (!store.db) {
      const db = open(store.path);
      try {
        db.exec(schema);
        store.db = db;
      } catch (e) {
        db.close();
        throw e;
      }
    }
    return store.db.prepare(sql);
  }
  const pack = (s) => Buffer.from(`${s}`, "utf16le");
  const unpack = (b) => (b == null ? null : Buffer.from(b).toString("utf16le"));
  class Storage {
    constructor() {
      throw new TypeError("Illegal constructor");
    }
    get length() {
      return query(this, "length", 0, 0, "SELECT count(*) AS n FROM nodejs_webstorage").get().n;
    }
    clear() {
      query(this, "clear", 0, 0, "DELETE FROM nodejs_webstorage").run();
    }
    getItem(key) {
      const stmt = query(this, "getItem", arguments.length, 1, "SELECT value FROM nodejs_webstorage WHERE key=?");
      return unpack(stmt.get(pack(key))?.value);
    }
    key(index) {
      const stmt = query(
        this,
        "key",
        arguments.length,
        1,
        "SELECT key FROM nodejs_webstorage ORDER BY key LIMIT 1 OFFSET ?"
      );
      return unpack(stmt.get(index >>> 0)?.key);
    }
    removeItem(key) {
      query(this, "removeItem", arguments.length, 1, "DELETE FROM nodejs_webstorage WHERE key=?").run(pack(key));
    }
    setItem(key, value) {
      const stmt = query(
        this,
        "setItem",
        arguments.length,
        2,
        `INSERT INTO nodejs_webstorage(key,value) VALUES (?,?)
        ON CONFLICT(key) DO UPDATE SET value=excluded.value`
      );
      const k = pack(key),
        v = pack(value);
      try {
        stmt.run(k, v);
      } catch (e) {
        if (!e.message.includes("QuotaExceeded")) throw e;
        throw new DOMException("Setting the value exceeded the quota", "QuotaExceededError");
      }
    }
  }
  for (const key of Object.getOwnPropertyNames(Storage.prototype)) {
    if (key !== "constructor") Object.defineProperty(Storage.prototype, key, { enumerable: true });
  }
  const { getItem, setItem, removeItem } = Storage.prototype;
  const visible = (obj, key) => typeof key === "string" && !Reflect.has(obj, key);
  const traps = {
    get(obj, key, receiver) {
      if (!visible(obj, key)) return Reflect.get(obj, key, receiver);
      return getItem.call(obj, key) ?? undefined;
    },
    set(obj, key, value) {
      if (typeof key === "symbol") return Reflect.set(obj, key, value);
      setItem.call(obj, key, value);
      return true;
    },
    has(obj, key) {
      return Reflect.has(obj, key) || (typeof key === "string" && getItem.call(obj, key) !== null);
    },
    deleteProperty(obj, key) {
      if (typeof key === "symbol") return Reflect.deleteProperty(obj, key);
      removeItem.call(obj, key);
      return true;
    },
    ownKeys(obj) {
      const keys = query(obj, "", 0, 0, "SELECT key FROM nodejs_webstorage ORDER BY key").all();
      return Reflect.ownKeys(obj).concat(keys.map((row) => unpack(row.key)).filter((key) => visible(obj, key)));
    },
    getOwnPropertyDescriptor(obj, key) {
      if (!visible(obj, key)) return Reflect.getOwnPropertyDescriptor(obj, key);
      const value = getItem.call(obj, key);
      if (value !== null) return { value, writable: true, configurable: true, enumerable: true };
    },
    defineProperty(obj, key, desc) {
      if (typeof key === "symbol") return Reflect.defineProperty(obj, key, desc);
      if ("get" in desc || "set" in desc) return false;
      setItem.call(obj, key, desc.value);
      return true;
    },
    preventExtensions() {
      return false;
    },
  };
  function create(path) {
    const obj = Object.create(Storage.prototype);
    const proxy = new Proxy(obj, traps);
    const store = { path };
    state.set(obj, store);
    state.set(proxy, store);
    return proxy;
  }
  let warned = false;
  for (const name of ["Storage", "sessionStorage", "localStorage"]) {
    const enumerable = name !== "Storage";
    const set = (value) =>
      Object.defineProperty(globalThis, name, { value, configurable: true, writable: true, enumerable });
    Object.defineProperty(globalThis, name, {
      enumerable,
      configurable: true,
      set,
      get() {
        if (!warned) {
          warned = true;
          process.emitWarning(
            "Web Storage is an experimental feature and might change at any time",
            "ExperimentalWarning"
          );
        }
        if (name === "localStorage" && !filename) {
          throw Object.assign(
            new TypeError("The argument '--localstorage-file' is an invalid localStorage location. Received ''"),
            { code: "ERR_INVALID_ARG_VALUE" }
          );
        }
        const value = name === "Storage" ? Storage : create(name === "sessionStorage" ? ":memory:" : filename);
        set(value);
        return value;
      },
    });
  }
});
