// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use lexe_utils::module::{export_default, ModuleInfo};
use rquickjs::{
    module::{Declarations, Exports, ModuleDef},
    prelude::{Async, Func, Opt},
    Class, Ctx, Function, Object, Result, Value,
};

pub use crate::lookup::set_default_result_order;
use crate::lookup::{
    get_default_result_order, lookup, lookup_promise, lookup_service_callback,
    lookup_service_promise, DNS_ADDRCONFIG, DNS_ALL, DNS_V4MAPPED,
};
use crate::resolver::NativeResolver;

mod lookup;
mod resolver;
mod wire;

const DNS_ERROR_CONSTANTS: [(&str, &str); 24] = [
    ("NODATA", "ENODATA"),
    ("FORMERR", "EFORMERR"),
    ("SERVFAIL", "ESERVFAIL"),
    ("NOTFOUND", "ENOTFOUND"),
    ("NOTIMP", "ENOTIMP"),
    ("REFUSED", "EREFUSED"),
    ("BADQUERY", "EBADQUERY"),
    ("BADNAME", "EBADNAME"),
    ("BADFAMILY", "EBADFAMILY"),
    ("BADRESP", "EBADRESP"),
    ("CONNREFUSED", "ECONNREFUSED"),
    ("TIMEOUT", "ETIMEOUT"),
    ("EOF", "EOF"),
    ("FILE", "EFILE"),
    ("NOMEM", "ENOMEM"),
    ("DESTRUCTION", "EDESTRUCTION"),
    ("BADSTR", "EBADSTR"),
    ("BADFLAGS", "EBADFLAGS"),
    ("NONAME", "ENONAME"),
    ("BADHINTS", "EBADHINTS"),
    ("NOTINITIALIZED", "ENOTINITIALIZED"),
    ("LOADIPHLPAPI", "ELOADIPHLPAPI"),
    ("ADDRGETNETWORKPARAMS", "EADDRGETNETWORKPARAMS"),
    ("CANCELLED", "ECANCELLED"),
];

// Each callback DNS query owns a resource independent of the Promise and
// of any other requests sharing its completion function.
fn query_completion<'js>(ctx: Ctx<'js>) -> Result<Function<'js>> {
    let request = lexe_async_hooks::NativeRequest::new(&ctx, "QUERYWRAP")?;
    Function::new(
        ctx,
        rquickjs::function::OnceFn::from(
            move |callback: Function<'js>,
                  args: rquickjs::function::Rest<Value<'js>>|
                  -> Result<()> {
                let _scope = request.enter()?;
                callback.call((args,))
            },
        ),
    )
}

const DNS_JS_FACTORY: &str = r#"(function (
  NativeResolver,
  defaultHandle,
  lookups,
  getDefaultResultOrder,
  setDefaultResultOrder,
  validators
) {
  "use strict";
  const { validateInt32 } = validators;

  const { lookupPromise, lookupServicePromise, lookupCallback, serviceCallback } = lookups;
  const VALID_RRTYPES = new Set([
    "A", "AAAA", "ANY", "CAA", "CNAME", "MX", "NAPTR",
    "NS", "PTR", "SOA", "SRV", "TLSA", "TXT",
  ]);

  function makeCodedError(Ctor, code, msg) {
    const err = new Ctor(msg);
    err.code = code;
    return err;
  }

  function wrongType(name, expected, value) {
    let actual;
    if (value == null) actual = String(value);
    else if (typeof value === "function") actual = "function " + value.name;
    else if (typeof value === "object" && value.constructor?.name) actual = "an instance of " + value.constructor.name;
    else {
      const inspected = typeof value === "number" || typeof value === "boolean"
        ? String(value) : require("node:util").inspect(value, { depth: -1 });
      actual = typeof value === "object" ? inspected : `type ${typeof value} (${inspected})`;
    }
    throw makeCodedError(TypeError, "ERR_INVALID_ARG_TYPE",
      `The "${name}" argument must be ${expected}. Received ${actual}`);
  }

  function validateHostname(hostname) {
    if (typeof hostname !== "string") wrongType("name", "of type string", hostname);
  }

  function lookupName(host) {
    if (!host) return "";
    if (typeof host !== "string") wrongType("hostname", "of type string", host);
    return host;
  }

  function validateRrtype(rrtype) {
    if (typeof rrtype !== "string") {
      wrongType("rrtype", "of type string", rrtype);
    }
    if (!VALID_RRTYPES.has(rrtype)) {
      throw makeCodedError(TypeError, "ERR_INVALID_ARG_VALUE", `The argument 'rrtype' is invalid. Received '${rrtype}'`);
    }
  }

  function validateCallback(cb) {
    if (typeof cb !== "function") {
      wrongType("callback", "of type function", cb);
    }
  }

  function parseResolverOptions(options) {
    if (options === undefined || options === null) {
      return { timeout: -1, tries: 4 };
    }
    if (typeof options !== "object") {
      throw makeCodedError(TypeError, "ERR_INVALID_ARG_TYPE", 'The "options" argument must be of type object');
    }
    const { timeout = -1, tries = 4 } = options;
    validateInt32(timeout, "options.timeout", -1);
    validateInt32(tries, "options.tries", 1);
    return { timeout, tries };
  }

  class ResolverBase {
    constructor(options) {
      if (options instanceof NativeResolver) {
        this._handle = options;
      } else {
        const parsed = parseResolverOptions(options);
        this._handle = new NativeResolver(parsed.timeout, parsed.tries);
      }
    }

    cancel() {
      this._handle.cancel();
    }

    getServers() {
      return this._handle.getServers() ?? [];
    }

    setServers(servers) {
      if (!Array.isArray(servers)) wrongType("servers", "an instance of Array", servers);
      // Snapshot the length, but check each property just before reading it:
      // sparse lists and getters which shrink the input are both valid.
      const list = [];
      for (let i = 0, n = servers.length; i < n; i++) {
        if (!(i in servers)) continue;
        const server = servers[i];
        if (typeof server !== "string") wrongType(`servers[${i}]`, "of type string", server);
        list.push(server);
      }
      this._handle.setServers(list);
    }

    setLocalAddress(ipv4, ipv6) {
      this._handle.setLocalAddress(ipv4, ipv6);
    }
  }

  class PromisesResolver extends ResolverBase {
    resolve(hostname, rrtype = "A") {
      validateHostname(hostname);
      validateRrtype(rrtype);
      return this._handle.query(hostname, rrtype, false);
    }

    resolve4(hostname, options) {
      validateHostname(hostname);
      const ttl = Boolean(options && typeof options === "object" && options.ttl);
      return this._handle.query(hostname, "A", ttl);
    }

    resolve6(hostname, options) {
      validateHostname(hostname);
      const ttl = Boolean(options && typeof options === "object" && options.ttl);
      return this._handle.query(hostname, "AAAA", ttl);
    }

    resolveAny(hostname) { validateHostname(hostname); return this._handle.query(hostname, "ANY", false); }
    resolveCaa(hostname) { validateHostname(hostname); return this._handle.query(hostname, "CAA", false); }
    resolveCname(hostname) { validateHostname(hostname); return this._handle.query(hostname, "CNAME", false); }
    resolveMx(hostname) { validateHostname(hostname); return this._handle.query(hostname, "MX", false); }
    resolveNaptr(hostname) { validateHostname(hostname); return this._handle.query(hostname, "NAPTR", false); }
    resolveNs(hostname) { validateHostname(hostname); return this._handle.query(hostname, "NS", false); }
    resolvePtr(hostname) { validateHostname(hostname); return this._handle.query(hostname, "PTR", false); }
    resolveSoa(hostname) { validateHostname(hostname); return this._handle.query(hostname, "SOA", false); }
    resolveSrv(hostname) { validateHostname(hostname); return this._handle.query(hostname, "SRV", false); }
    resolveTlsa(hostname) { validateHostname(hostname); return this._handle.query(hostname, "TLSA", false); }
    resolveTxt(hostname) { validateHostname(hostname); return this._handle.query(hostname, "TXT", false); }

    reverse(ip) {
      this._handle.validateReverseIp(ip);
      return this._handle.reverse(ip);
    }
  }

  function completeQuery(promise, cb) {
    const complete = lookups.queryCompletion();
    promise.then((result) => complete(cb, null, result), (error) => complete(cb, error));
  }

  class CallbackResolver extends ResolverBase {
    resolve(hostname, rrtypeOrCb, cb) {
      let rrtype = rrtypeOrCb;
      if (typeof rrtypeOrCb === "function") {
        cb = rrtypeOrCb;
        rrtype = "A";
      }
      validateHostname(hostname);
      validateRrtype(rrtype);
      validateCallback(cb);
      completeQuery(this._handle.query(hostname, rrtype, false), cb);
    }

    resolve4(hostname, optionsOrCb, cb) {
      let ttl = false;
      if (typeof optionsOrCb === "function") {
        cb = optionsOrCb;
      } else if (optionsOrCb && typeof optionsOrCb === "object") {
        ttl = Boolean(optionsOrCb.ttl);
      }
      validateHostname(hostname);
      validateCallback(cb);
      completeQuery(this._handle.query(hostname, "A", ttl), cb);
    }

    resolve6(hostname, optionsOrCb, cb) {
      let ttl = false;
      if (typeof optionsOrCb === "function") {
        cb = optionsOrCb;
      } else if (optionsOrCb && typeof optionsOrCb === "object") {
        ttl = Boolean(optionsOrCb.ttl);
      }
      validateHostname(hostname);
      validateCallback(cb);
      completeQuery(this._handle.query(hostname, "AAAA", ttl), cb);
    }

    reverse(ip, cb) {
      const checked = this._handle.validateReverseIp(ip);
      validateCallback(cb);
      completeQuery(this._handle.reverse(checked), cb);
    }
  }

  for (const [method, rrtype] of [
    ["resolveAny", "ANY"],
    ["resolveCaa", "CAA"],
    ["resolveCname", "CNAME"],
    ["resolveMx", "MX"],
    ["resolveNaptr", "NAPTR"],
    ["resolveNs", "NS"],
    ["resolvePtr", "PTR"],
    ["resolveSoa", "SOA"],
    ["resolveSrv", "SRV"],
    ["resolveTlsa", "TLSA"],
    ["resolveTxt", "TXT"],
  ]) {
    CallbackResolver.prototype[method] = function (hostname, options, cb) {
      if (typeof options === "function") cb = options;
      validateHostname(hostname);
      validateCallback(cb);
      completeQuery(this._handle.query(hostname, rrtype, false), cb);
    };
  }

  for (const { prototype } of [CallbackResolver, PromisesResolver]) {
    for (const key of Object.getOwnPropertyNames(prototype)) {
      if (key !== "constructor") Object.defineProperty(prototype, key, { enumerable: true });
    }
  }

  // Name constructors nicely for diagnostics without leaking to globalThis
  Object.defineProperty(PromisesResolver, "name", { value: "Resolver" });
  Object.defineProperty(CallbackResolver, "name", { value: "Resolver" });

  const defaultPromiseResolver = new PromisesResolver(defaultHandle);
  const defaultCallbackResolver = new CallbackResolver(defaultHandle);

  const promises = {
    Resolver: PromisesResolver,
    lookup(hostname, options) {
      return lookupPromise(lookupName(hostname), options);
    },
    lookupService(address, port) {
      if (arguments.length !== 2) throw makeCodedError(TypeError, "ERR_MISSING_ARGS",
        'The "address" and "port" arguments must be specified');
      return lookupServicePromise(address, port);
    },
    getDefaultResultOrder,
    setDefaultResultOrder,
    getServers: () => defaultPromiseResolver.getServers(),
    setServers: (servers) => defaultPromiseResolver.setServers(servers),
    resolve: (hostname, rrtype) => defaultPromiseResolver.resolve(hostname, rrtype),
    resolve4: (hostname, opts) => defaultPromiseResolver.resolve4(hostname, opts),
    resolve6: (hostname, opts) => defaultPromiseResolver.resolve6(hostname, opts),
    resolveAny: (hostname) => defaultPromiseResolver.resolveAny(hostname),
    resolveCaa: (hostname) => defaultPromiseResolver.resolveCaa(hostname),
    resolveCname: (hostname) => defaultPromiseResolver.resolveCname(hostname),
    resolveMx: (hostname) => defaultPromiseResolver.resolveMx(hostname),
    resolveNaptr: (hostname) => defaultPromiseResolver.resolveNaptr(hostname),
    resolveNs: (hostname) => defaultPromiseResolver.resolveNs(hostname),
    resolvePtr: (hostname) => defaultPromiseResolver.resolvePtr(hostname),
    resolveSoa: (hostname) => defaultPromiseResolver.resolveSoa(hostname),
    resolveSrv: (hostname) => defaultPromiseResolver.resolveSrv(hostname),
    resolveTlsa: (hostname) => defaultPromiseResolver.resolveTlsa(hostname),
    resolveTxt: (hostname) => defaultPromiseResolver.resolveTxt(hostname),
    reverse: (ip) => defaultPromiseResolver.reverse(ip),
  };

  const callbacks = {
    lookup(hostname, options, callback) {
      hostname = lookupName(hostname);
      if (typeof options === "function") { callback = options; options = undefined; }
      validateCallback(callback);
      return lookupCallback(hostname, options, callback);
    },
    lookupService(address, port, callback) {
      if (arguments.length !== 3) throw makeCodedError(TypeError, "ERR_MISSING_ARGS",
        'The "address", "port", and "callback" arguments must be specified');
      return serviceCallback(address, port, callback);
    },
    Resolver: CallbackResolver,
    getServers: () => defaultCallbackResolver.getServers(),
    setServers: (servers) => defaultCallbackResolver.setServers(servers),
    resolve: (hostname, rrtypeOrCb, cb) => defaultCallbackResolver.resolve(hostname, rrtypeOrCb, cb),
    resolve4: (hostname, optsOrCb, cb) => defaultCallbackResolver.resolve4(hostname, optsOrCb, cb),
    resolve6: (hostname, optsOrCb, cb) => defaultCallbackResolver.resolve6(hostname, optsOrCb, cb),
    resolveAny: (hostname, options, cb) => defaultCallbackResolver.resolveAny(hostname, options, cb),
    resolveCaa: (hostname, options, cb) => defaultCallbackResolver.resolveCaa(hostname, options, cb),
    resolveCname: (hostname, options, cb) => defaultCallbackResolver.resolveCname(hostname, options, cb),
    resolveMx: (hostname, options, cb) => defaultCallbackResolver.resolveMx(hostname, options, cb),
    resolveNaptr: (hostname, options, cb) => defaultCallbackResolver.resolveNaptr(hostname, options, cb),
    resolveNs: (hostname, options, cb) => defaultCallbackResolver.resolveNs(hostname, options, cb),
    resolvePtr: (hostname, options, cb) => defaultCallbackResolver.resolvePtr(hostname, options, cb),
    resolveSoa: (hostname, options, cb) => defaultCallbackResolver.resolveSoa(hostname, options, cb),
    resolveSrv: (hostname, options, cb) => defaultCallbackResolver.resolveSrv(hostname, options, cb),
    resolveTlsa: (hostname, options, cb) => defaultCallbackResolver.resolveTlsa(hostname, options, cb),
    resolveTxt: (hostname, options, cb) => defaultCallbackResolver.resolveTxt(hostname, options, cb),
    reverse: (ip, cb) => defaultCallbackResolver.reverse(ip, cb),
  };

  return { promises, callbacks };
})"#;

#[derive(rquickjs::JsLifetime)]
struct DnsRuntimeCache<'js> {
    promises: Object<'js>,
    callbacks: Object<'js>,
}

fn shared_dns_objects<'js>(ctx: &Ctx<'js>) -> Result<(Object<'js>, Object<'js>)> {
    if let Some(cached) = ctx.userdata::<DnsRuntimeCache>() {
        return Ok((cached.promises.clone(), cached.callbacks.clone()));
    }

    let native_resolver_ctor = Class::<NativeResolver>::create_constructor(ctx)?
        .expect("NativeResolver must have constructor");

    let default_handle = Class::instance(ctx.clone(), NativeResolver::new(Opt(None), Opt(None)))?;
    let lookups = Object::new(ctx.clone())?;
    lookups.set("lookupPromise", Func::from(Async(lookup_promise)))?;
    lookups.set("lookupServicePromise", Func::from(lookup_service_promise))?;
    lookups.set("lookupCallback", Func::from(lookup))?;
    lookups.set("queryCompletion", Func::from(query_completion))?;
    lookups.set("serviceCallback", Func::from(lookup_service_callback))?;
    let get_order_fn = Function::new(ctx.clone(), get_default_result_order)?;
    let set_order_fn = Function::new(ctx.clone(), set_default_result_order)?;

    let factory: Function = ctx.eval(DNS_JS_FACTORY)?;
    let bundle: Object = factory.call((
        native_resolver_ctor,
        default_handle,
        lookups,
        get_order_fn,
        set_order_fn,
        lexe_utils::error::validators(ctx)?,
    ))?;

    let promises: Object = bundle.get("promises")?;
    for (k, v) in DNS_ERROR_CONSTANTS {
        promises.set(k, v)?;
    }
    let callbacks: Object = bundle.get("callbacks")?;

    let _ = ctx.store_userdata(DnsRuntimeCache {
        promises: promises.clone(),
        callbacks: callbacks.clone(),
    });
    if let Some(cached) = ctx.userdata::<DnsRuntimeCache>() {
        return Ok((cached.promises.clone(), cached.callbacks.clone()));
    }
    Ok((promises, callbacks))
}

pub struct DnsModule;

impl ModuleDef for DnsModule {
    fn declare(declare: &Declarations) -> Result<()> {
        for (k, _) in DNS_ERROR_CONSTANTS {
            declare.declare(k)?;
        }
        declare.declare("ADDRCONFIG")?;
        declare.declare("V4MAPPED")?;
        declare.declare("ALL")?;

        declare.declare("lookup")?;
        declare.declare("lookupService")?;
        declare.declare("getDefaultResultOrder")?;
        declare.declare("setDefaultResultOrder")?;
        declare.declare("getServers")?;
        declare.declare("setServers")?;
        declare.declare("Resolver")?;
        declare.declare("resolve")?;
        declare.declare("resolve4")?;
        declare.declare("resolve6")?;
        declare.declare("resolveAny")?;
        declare.declare("resolveCaa")?;
        declare.declare("resolveCname")?;
        declare.declare("resolveMx")?;
        declare.declare("resolveNaptr")?;
        declare.declare("resolveNs")?;
        declare.declare("resolvePtr")?;
        declare.declare("resolveSoa")?;
        declare.declare("resolveSrv")?;
        declare.declare("resolveTlsa")?;
        declare.declare("resolveTxt")?;
        declare.declare("reverse")?;
        declare.declare("promises")?;

        declare.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        fn promises(ctx: Ctx<'_>) -> Result<Object<'_>> {
            Ok(shared_dns_objects(&ctx)?.0)
        }
        let (_, callbacks) = shared_dns_objects(ctx)?;

        export_default(ctx, exports, |default| {
            for (k, v) in DNS_ERROR_CONSTANTS {
                default.set(k, v)?;
            }
            default.set("ADDRCONFIG", DNS_ADDRCONFIG)?;
            default.set("V4MAPPED", DNS_V4MAPPED)?;
            default.set("ALL", DNS_ALL)?;

            use lexe_utils::primordials::{BasePrimordials, Primordial};
            let args = BasePrimordials::get(ctx)?.custom_promisify_args.clone();
            for (key, fields) in [
                ("lookup", ["address", "family"]),
                ("lookupService", ["hostname", "service"]),
            ] {
                let method: Function = callbacks.get(key)?;
                method.prop(
                    args.as_atom(),
                    rquickjs::object::Property::from(fields.to_vec()).configurable(),
                )?;
                default.set(key, method)?;
            }
            default.set(
                "getDefaultResultOrder",
                Func::from(get_default_result_order),
            )?;
            default.set(
                "setDefaultResultOrder",
                Func::from(set_default_result_order),
            )?;

            for key in [
                "Resolver",
                "getServers",
                "setServers",
                "resolve",
                "resolve4",
                "resolve6",
                "resolveAny",
                "resolveCaa",
                "resolveCname",
                "resolveMx",
                "resolveNaptr",
                "resolveNs",
                "resolvePtr",
                "resolveSoa",
                "resolveSrv",
                "resolveTlsa",
                "resolveTxt",
                "reverse",
            ] {
                default.set(key, callbacks.get::<_, Value>(key)?)?;
            }

            default.prop(
                "promises",
                rquickjs::object::Accessor::new_get(promises)
                    .enumerable()
                    .configurable(),
            )?;
            Ok(())
        })?;

        Ok(())
    }
}

impl From<DnsModule> for ModuleInfo<DnsModule> {
    fn from(val: DnsModule) -> Self {
        ModuleInfo {
            name: "dns",
            module: val,
        }
    }
}

pub struct DnsPromisesModule;

impl ModuleDef for DnsPromisesModule {
    fn declare(declare: &Declarations) -> Result<()> {
        for (k, _) in DNS_ERROR_CONSTANTS {
            declare.declare(k)?;
        }
        declare.declare("lookup")?;
        declare.declare("lookupService")?;
        declare.declare("getDefaultResultOrder")?;
        declare.declare("setDefaultResultOrder")?;
        declare.declare("getServers")?;
        declare.declare("setServers")?;
        declare.declare("Resolver")?;
        declare.declare("resolve")?;
        declare.declare("resolve4")?;
        declare.declare("resolve6")?;
        declare.declare("resolveAny")?;
        declare.declare("resolveCaa")?;
        declare.declare("resolveCname")?;
        declare.declare("resolveMx")?;
        declare.declare("resolveNaptr")?;
        declare.declare("resolveNs")?;
        declare.declare("resolvePtr")?;
        declare.declare("resolveSoa")?;
        declare.declare("resolveSrv")?;
        declare.declare("resolveTlsa")?;
        declare.declare("resolveTxt")?;
        declare.declare("reverse")?;

        declare.declare("default")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()> {
        let (promises, _) = shared_dns_objects(ctx)?;
        lexe_utils::module::export_object(exports, promises)
    }
}

impl From<DnsPromisesModule> for ModuleInfo<DnsPromisesModule> {
    fn from(val: DnsPromisesModule) -> Self {
        ModuleInfo {
            name: "dns/promises",
            module: val,
        }
    }
}
