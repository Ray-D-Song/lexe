import { jobDiagnostic, nativeDiagnostic } from "./process.mjs";

// The group is the first explanation supported by the evidence. Only a
// reduced public repro or a reviewed crash is considered confirmation.
const issue = (priority, group, action, confidence = "candidate") => ({
  priority,
  group,
  action,
  confidence,
});
const blocked = (group, action) => issue("review", group, action, "blocked");
const observed = (priority, group, action) => issue(priority, group, action, "observed");

const target = [
  "fs.target",
  "Resolve directory entries against the requested root and verify the selected file's contents.",
];
const crashes = [
  [
    "worker.stack",
    "Reserve native stack headroom and deliver a catchable worker RangeError.",
    "worker/boundary/stack-limit",
    "test-worker-stack-overflow.js",
    "test-worker-stack-overflow-stack-size.js",
  ],
  [
    "worker.teardown",
    "Prevent late timer registration while draining worker I/O. Release callbacks before freeing the runtime.",
    "worker/boundary/io-terminate",
    "test-worker-fshandles-open-close-on-termination.js",
  ],
  [
    "webcrypto.jwk",
    "Parse the standard RSA-OAEP JWK label without indexing past its end.",
    "webcrypto/boundary/public-jwk",
    "test-webcrypto-export-import-rsa.js",
  ],
  [
    "crypto.view",
    "Compute the fill range relative to the byte view once. Preserve guard bytes.",
    "crypto-randomfill/contracts",
    "test-crypto-randomfillsync-regression.js",
  ],
  [
    "http.reentrant-close",
    "Release the server borrow and defer getConnections callbacks before close().",
    "http-close/contracts",
    "test-http-unix-socket-keep-alive.js",
  ],
  [
    "http.unix-transfer",
    "Transfer the Unix transport and its read waiter to the custom HTTP connection.",
    "http-custom-unix/client",
    "http-custom-unix/both",
    "test-http-client-with-create-connection.js",
  ],
];

const contracts = {
  "fs/boundary/write-range": [
    "fs.write-range",
    "Validate the view offset and length before writing or advancing the descriptor. Preserve error timing.",
  ],
  "zlib/drain-esm": [
    "zlib.flush-order",
    "Dispatch flush callbacks after drain under ESM and CJS entry points. Read writableNeedDrain in the callback.",
  ],
  "net/regression/blocklist": [
    "net.blocklist-clone",
    "Preserve the BlockList brand, methods and shared address rules across a MessageChannel.",
  ],
  "vm/regression/context-console": [
    "vm.console",
    "Expose the default console inside a worker VM context with breakOnSigint.",
  ],
  "worker/regression/execve-guard": [
    "worker.execve",
    "Report ERR_WORKER_UNSUPPORTED_OPERATION inside worker threads.",
    "P2",
  ],
  "worker/regression/transfer-cancel": [
    "worker.transfer",
    "Stop transfer-list iteration on termination without emitting a spurious worker error.",
  ],
  "module/regression/addon-condition": [
    "module.addon-condition",
    "Honor node-addons in exports and propagate --no-addons to workers.",
  ],
  "buffer/boundary/shared-view": [
    "buffer.shared",
    "Accept buffer-like objects wrapping SharedArrayBuffer and match the resulting length.",
  ],
  "http/boundary/response-pressure": [
    "http.pressure",
    "Honor the high water mark on HTTP responses and release queued writes on drain.",
  ],
  "process/boundary/preload-argv": [
    "process.preload",
    "Move --import arguments to execArgv and preserve the entry and user arguments in argv.",
  ],
  "worker/failure": ["worker.error", "Preserve message, cause and stack as separate Worker error fields."],
  "child_process/backpressure": [
    "child.stdin",
    "Return false at the high water mark, resume on drain and preserve bytes.",
  ],
  "exit-timer/contracts": [
    "process.exit",
    "Prevent timers scheduled from exit handlers from running after exit.",
  ],
  "brotli-flow/contracts": ["zlib.pressure", "Bound queued decompressed bytes while the consumer is paused."],
  "dns/contracts": [
    "dns.local-address",
    "Handle both address families and validate duplicate families in both Resolver APIs.",
  ],
  "net/contracts": ["net.address", "Implement SocketAddress.parse and both static type guards."],
  "vm/contracts": ["vm.options", "Handle filename shorthand and context branding consistently."],
  "mime/contracts": ["util.mime", "Align MIMEParams serialization, mutation and iteration.", "P2"],
  "encoding/contracts": [
    "text.decoder",
    "Check decoding tables against the pinned runtime and preserve encoding error codes.",
  ],
  "sqlite/contracts": [
    "sqlite.range",
    "Check the signed integer boundary with default and BigInt reads. Avoid silent rounding.",
    "P2",
  ],
  "structuredClone/contracts": ["clone.cause", "Retain the Error.cause graph during structured cloning."],
  "web/contracts": [
    "web.properties",
    "Align Request fields, consumed-body errors, WebSocket attributes and DOMException branding.",
  ],
  "module/contracts": ["module.prefix", "Unify node: prefix recognition and builtin lookup."],
  "test/contracts": ["module.test-reporters", "Implement the node:test/reporters entry point.", "P2"],
  "fs-stream/contracts": ["fs.stream", "Align ReadStream and WriteStream methods and pending/closed state."],
};

function fatalCase(r) {
  if (
    /^fs\/(?:open|position)\/a/.test(r.id) &&
    r.diff?.some(
      (d) =>
        (d.key === "contents" && typeof d.actual === "string" && typeof d.expected === "string") ||
        (d.key === "stored" && d.expected?.hex && d.actual?.hex)
    )
  )
    return issue(
      "P0",
      "fs.append-position",
      "Use platform-correct positioned writes on append descriptors. Check the resulting bytes as well as the count.",
      "confirmed"
    );
  if (
    r.id.startsWith("vm/boundary/") &&
    r.diff?.some((d) => d.expected === "intended" && d.actual === "neighbor")
  )
    return issue(
      "P0",
      "vm.referrer",
      "Resolve the default dynamic import relative to the specified script filename and verify module identity.",
      "confirmed"
    );
  const name = r.kind === "upstream" ? r.id.split("/").at(-1) : r.id;
  if (
    r.id === "fs/boundary/write-range" &&
    r.diff?.some(({ expected, actual }) =>
      ["contents", "cursor"].some(
        (key) =>
          typeof actual?.[key] === "string" &&
          typeof expected?.[key] === "string" &&
          actual[key] !== expected[key]
      )
    )
  )
    return issue("P0", ...contracts[r.id], "confirmed");
  if (
    r.id === "fs/boundary/lookup" &&
    r.diff?.some((d) => d.actual?.contents === "neighbor" && d.expected?.contents === "expected")
  )
    return issue("P0", ...target, "confirmed");
  const native = /^SIG(?:SEGV|ABRT|BUS|ILL|TRAP|FPE|XFSZ)$/;
  if (r.kind === "interop") {
    // The wrapper is always Node. Check both peers independently, including
    // the case where the other peer already returned zero.
    const sides = ["client", "server"].filter((side) => native.test(r.observed?.[side + ".exit"]));
    if (!sides.length && !native.test(r.lexe?.signal)) return;
    const role = r.id.split("/").at(-1);
    if (!sides.length || (role !== "both" && !sides.includes(role)))
      return blocked(
        "peer.reference",
        "Isolate the Node peer or peer controller signal before attributing it to Lexe."
      );
  } else if (!native.test(r.lexe?.signal)) return;
  if (name === "test-process-exit-handler.js") return observed("P1", ...contracts["exit-timer/contracts"]);
  const known = crashes.find(([, , ...ids]) => ids.includes(name));
  if (known) return issue("P0", known[0], known[1], "confirmed");
  return issue(
    "P0",
    "native.signal",
    "Isolate the signal, distinguish explicit abort() from a host crash and capture a native trace."
  );
}

const patterns = [
  ["test_runner", /^(?:runner|test-runner|node-test|test-module)/],
  [
    "module",
    /^(?:commonjs|es-module|esm|module|cjs|require|import|exports|package|policy|preserve-symlinks|source-map|compile-cache)/,
  ],
  ["child_process", /^(?:child|fork|spawn|exec|ipc|send-handle)/],
  ["async_hooks", /^(?:async-(?:hook|local|resource)|asynclocalstorage|graph|trigger-async)/],
  ["worker", /^(?:worker|messageport|message-channel|broadcastchannel|transferable|mark-as)/],
  ["stream", /^(?:streams?|readable|writable|duplex|transform|pipe|passthrough|pipeline|backpressure)/],
  [
    "process",
    /^(?:process|signal|exit|beforeexit|stdin|stdout|stderr|uncaught|unhandled|nexttick|next-tick|tick-|promise-|env-|abort-on|warnings?)/,
  ],
  ["cli", /^(?:cli|node-options|node-output|node-run|flag|watch-mode|eval|options|permission)/],
  ["events", /^(?:event|once|abortsignal|abortcontroller)/],
  ["timers", /^(?:timer|settimeout|setinterval|setimmediate|clearimmediate)/],
  ["url", /^(?:url|whatwg-url|querystring|fileurl)/],
  [
    "web",
    /^(?:fetch|blob|file-api|websocket|formdata|webstream|whatwg|structured-clone|domexception|navigator|global-web)/,
  ],
  ["text", /^(?:string-decoder|text|encoding|icu|intl|atob|btoa)/],
  ["net", /^(?:tcp|socket|blocklist|net-|ip-|connect-)/],
  ["http2", /^h2-/],
  ["http", /^(?:set-http|http-|outgoing|incoming)/],
  ["diagnostics", /^(?:diagnostic|trace|perf|performance|inspector|report|heap|snapshot|v8|gc-|prof-|debug)/],
  ["fs", /^(?:filehandle|file-|fs-|dir-|watch-|mkdir|readdir|readfile|writefile|stat-)/],
];
export function area(r) {
  if (r.kind === "surface") return r.id.replace(/^node:/, "");
  if (r.kind === "interop") return r.id.split("-")[0].split("/")[0].replace(/^h2$/, "http2");
  if (r.kind === "wpt") return r.id.split("/")[1].split(".")[0];
  if (r.kind === "test262") {
    const [, , name, sub] = r.id.split("/");
    return (
      "js/" +
      (name.includes(".js#")
        ? "Intl"
        : name === "statements" || name === "expressions"
          ? sub?.split(".js#")[0]
          : name)
    );
  }
  if (r.kind === "safety") return r.boundary;
  if (r.kind === "behavior") return r.id.split("/")[0];
  const [, suite, file] = r.id.split("/");
  if (suite === "async-hooks") return "async_hooks";
  if (suite === "module-hooks" || suite === "es-module") return "module";
  const id = file.replace(/^test-/, "").toLowerCase();
  const named = patterns.find(([, pattern]) => pattern.test(id));
  if (named) return named[0];
  const prefix = id.split(/[-.]/)[0];
  return /^(?:assert|buffer|cluster|console|crypto|dgram|dns|domain|fs|http|http2|https|net|os|path|process|punycode|readline|repl|sqlite|tls|tty|util|vm|wasi|webcrypto|zlib)$/.test(
    prefix
  )
    ? prefix
    : "runtime";
}

export function diagnostic(r) {
  const p = r.status.startsWith("baseline-") || r.status === "registration-blocked" ? r.node : r.lexe;
  return [p?.fault, p?.native, p?.jobError, p?.stderr, p?.stdout]
    .filter(Boolean)
    .join("\n")
    .replace(/\u001b\[[0-9;]*m/g, "")
    .trim();
}

function behavior(r) {
  const id = r.id;
  if (id === "console/iterator/delete")
    return observed(
      "P1",
      "console.iterator",
      "Forward console arguments independently of user array iterators."
    );
  if (id === "process/iterator/delete")
    return observed(
      "P1",
      "process.rejection-iterator",
      "Deliver pending rejections without iterating user-modifiable arrays."
    );
  // Only the node:test/reporters slot differs. Reuse the same group as
  // require/import so that one missing module gets one acceptance check.
  if (
    id === "module/contracts" &&
    r.diff?.length === 1 &&
    r.diff[0].key === "prefix" &&
    JSON.stringify(r.diff[0].expected) === "[false,true,true,true,false]" &&
    JSON.stringify(r.diff[0].actual) === "[false,true,false,true,false]"
  )
    return absentModule("test/reporters");
  if (id.startsWith("fs/readdir/")) {
    const d = r.diff?.find((d) => d.key === "entries");
    if (d?.expected?.error)
      return observed(
        "P2",
        "fs.recursive-buffer",
        "Test Node's recursive Buffer error independently of path construction."
      );
    if (d?.actual?.some?.((entry) => entry.absolute) && d.expected?.every?.((entry) => !entry.absolute))
      return observed("P0", ...target);
    return observed(
      "P1",
      "fs.dirent",
      "Separate each recursive Dirent basename from its actual parent directory."
    );
  }
  if (id.startsWith("fs/cp/") && r.diff?.every((d) => d.expected?.code && d.actual?.code === d.expected.code))
    return observed("P2", "fs.system-error", "Preserve SystemError class and details in promise-based cp.");
  if (id.startsWith("text/convert/"))
    return /\/[345]$/.test(id)
      ? observed(
          "P1",
          "text.usv",
          "Replace lone surrogates consistently across URL, encoding and body conversions."
        )
      : observed("P1", "text.coercion", "Align argument coercion and encodeInto type errors.");
  if (contracts[id]) {
    const [group, action, p = "P1"] = contracts[id];
    return observed(p, group, action);
  }
  return observed(
    "P1",
    area(r) + ".behavior",
    "Replay the recorded inputs and compare the first divergent return or state transition."
  );
}

function interop(r) {
  const [scenario, role] = r.id.split("/");
  if (/^(?:tcp|udp)-(?:client|server)-blocklist$/.test(scenario)) {
    const side = scenario.split("-")[1];
    const action =
      "Apply address rules before connecting or sending and before delivering a socket or datagram.";
    // An error-code mismatch alone does not show an unwanted connection.
    if (
      (role === side || role === "both") &&
      r.control?.[side + ".match"] === true &&
      r.observed?.[side + ".match"] === true &&
      r.control?.["server.requests"] === 0 &&
      r.observed?.["server.requests"] > 0
    )
      return issue("P0", "net.blocklist", action, "confirmed");
    return issue("P1", "net.blocklist", action);
  }
  if (
    scenario.startsWith("http-") &&
    r.diff?.some((d) => d.key === "client.response" && d.expected?.[3] === "last" && d.actual?.[3] == null)
  )
    return observed(
      "P1",
      "http.trailers",
      "Emit queued HTTP/1 response trailers on the server for TCP and Unix sockets."
    );
  const mapping = {
    websocket: ["websocket.fields", "Report negotiated extensions and queued send bytes.", "P2"],
    "h2-late": ["http2.queue", "Keep DATA and end-of-stream pending until a consumer attaches."],
    "h2-push": ["http2.queue", "Keep DATA and end-of-stream pending until a consumer attaches."],
    "h2-async": ["http2.iterator", "Implement the readable stream contract used by async iteration."],
    "h2-slow-fast": [
      "http2.flow",
      "Isolate read pressure per stream so a paused stream cannot stall a second response.",
    ],
    "h2-before-connect": [
      "http2.close",
      "Cancel queued requests on close before connect. Verify the peer sees no request.",
    ],
    "h2-late-write": [
      "http2.end",
      "Reject writes after end and preserve asynchronous finish, error and close ordering.",
    ],
  };
  const [group, action, p = "P1"] = mapping[scenario] ?? [
    area(r) + ".peer",
    "Check peer effects, completion and close sequencing against the Node control.",
  ];
  return observed(p, group, action);
}

function wpt(r, log) {
  if (/WPT done timeout/.test(log))
    return issue(
      "P1",
      "wpt.deadline",
      "Distinguish an unresolved stream or Blob operation from the adapter deadline."
    );
  const rules = [
    [
      /lone-surrogates|surrogates|unpaired surrogate/i,
      "text.usv",
      "Replace lone surrogates consistently across URL, encoding and body conversions.",
    ],
    [
      /WebCryptoAPI/,
      "webcrypto.webidl",
      "Review algorithm normalization, key object identity and argument view validation.",
    ],
    [/fetch\.api\.headers/, "fetch.headers", "Align record conversion, key ordering and header grouping."],
    [
      /response-stream|response-error-from-stream|body-override/,
      "fetch.body",
      "Propagate stream errors, disturbed/locked state and body overrides.",
    ],
    [
      /fetch\.api\.response/,
      "fetch.response",
      "Validate status fields, immutable headers and Response factory defaults.",
    ],
    [/fetch\.api/, "fetch.request", "Align Request validation and method/body constraints."],
    [
      /streams\.piping/,
      "webstreams.pipe",
      "Check pipeTo/pipeThrough locking, abort, error propagation and pressure.",
    ],
    [
      /readable-byte-streams/,
      "webstreams.byob",
      "Align BYOB ownership, pull-into queues and detached views.",
    ],
    [/streams\.readable/, "webstreams.read", "Validate reader release, async iteration and tee algorithms."],
    [
      /urlsearchparams/,
      "url.parameters",
      "Preserve UTF-16 key order, parameter iteration and linked URL updates.",
    ],
    [/url\.test/, "url.parse", "Check WHATWG parsing, setters, file URLs and blob origin."],
    [/DOMException/, "web.dom-exception", "Align construction, branding and Error inheritance."],
  ];
  const [, key, action] = rules.find(([regex]) => regex.test(r.id + " " + log.slice(0, 120))) ?? [
    null,
    "web.wpt",
    "Compare the first failed WPT assertion with the same wrapper in Node.",
  ];
  return observed("P1", key, action);
}

// Attribute each failed assertion once. Prefer the contract named by the
// test to an incidental exception from the operation that exercised it.
function temporalIssue(r) {
  const id = r.id.toLowerCase();
  const group = (name, action) =>
    issue(id.startsWith("test262/staging/") ? "P2" : "P1", "temporal." + name, action);
  if (/prop-desc|descriptor|this-value|wrong-receiver|invalid-receiver|not-a-constructor|tostringtag|\/(?:length|name|keys|builtin|constructor|prototype)\.js/.test(id))
    return group("intrinsics", "Check receiver slots, intrinsic prototypes and property descriptors.");
  if (/tolocalestring|datetimeformat|durationformat|date-time-format/.test(id))
    return group("intl", "Check calendar matching, requested fields and time zone handling in ECMA-402.");
  if (/calendar|weekofyear|yearofweek|\/era|monthcode|leap-month|chinese|hebrew|islamic|japanese/.test(id))
    return group("calendar", "Check calendar field resolution, era, leap month and reference date.");
  if (/observable|order-of|arguments-order|to-primitive|toprimitive|valueof|coercion|options?-(?:wrong|invalid|type)|throws-if|missing-arguments/.test(id))
    return group("coercion", "Check the observable order of field reads, option validation and conversions.");
  if (/time-?zone|offset|disambiguation|transition|startofday|hoursinday|daylight|dst-|\/now\//.test(id))
    return group("zone", "Verify zone parsing, local time resolution and offset transitions.");
  if (/fractional|epoch|nanoseconds|\/tostring\/|\/tojson\/|precision|limits|out-of-range/.test(id))
    return group("precision", "Check the exact epoch, range limits and precision of serialized values.");
  if (/string|parse|annotation|separator|iso-?8601|expanded-year|unicode-minus/.test(id))
    return group("parse", "Verify ISO/IXDTF parsing, annotations and invalid input rejection.");
  if (/\/(?:since|until|round|total|add|subtract)\/|relativeto|rounding|smallestunit|largestunit/.test(id))
    return group("arithmetic", "Check balancing, relative dates, difference units and rounding.");
  return group("conversion", "Check constructors, property bags, field replacement and cross-type conversion.");
}

function language(r, log) {
  const [, set, name, part] = r.id.split("/");
  const builtin = name.includes(".js#") ? "Intl" : name;
  if (r.status === "bad-output" && !/AsyncTestFailure|error executing job/.test(log))
    return blocked(
      "test262.completion",
      "Verify async completion or output corruption in the JS test adapter."
    );
  if (/dynamic import callback|ERR_VM_DYNAMIC_IMPORT/.test(log))
    return blocked("test262.import", "Verify support for dynamic import in the VM adapter.");
  if (r.oracle === "test262") return temporalIssue(r);
  if (set === "harness" || set === "staging")
    return issue(
      "P2",
      "test262." + set,
      "Triage the harness or staging requirement separately from normative tests."
    );
  if (set === "intl402")
    return issue(
      "P1",
      "test262.intl." + builtin,
      "Check locale data, formatting, option coercion and intrinsics for Intl." + builtin + "."
    );
  if (set === "language" && part === "dynamic-import")
    return issue(
      "P1",
      "test262.import",
      "Check dynamic import referrers, error classes and module namespace semantics."
    );
  if (/value is not iterable|AsyncFromSyncIterator/.test(log + r.id))
    return issue(
      "P1",
      "test262.iterator",
      "Trace sync-to-async iterator conversion, rejection handling and closing."
    );
  if (set === "language" && part === "class")
    return issue("P1", "test262.class", "Compare class evaluation, property names and field initialization.");
  if ((builtin === "RegExp" || builtin === "String") && /SyntaxError: duplicate group name/.test(log))
    return issue("P1", "test262.RegExp", "Allow repeated names in mutually exclusive RegExp alternatives.");
  if (builtin === "RegExp" && part === "regexp-modifiers")
    return issue("P1", "test262.regexp-modifiers", "Check inline RegExp modifier parsing and evaluation.");
  if (builtin === "RegExp" && part === "property-escapes")
    return issue(
      "P1",
      "test262.regexp-properties",
      "Check supported Unicode property escapes and character data."
    );
  if (builtin === "Atomics" && /waitAsync/.test(r.id + log))
    return issue(
      "P1",
      "test262.atomics-wait",
      "Verify the JS host provides Atomics.waitAsync and asynchronous completion."
    );
  if (set === "annexB")
    return issue("P2", "test262.annexB", "Verify legacy web-compatible semantics in script mode.");
  if (set === "language")
    return issue(
      "P1",
      "test262." + builtin,
      "Check " + builtin + " in the correct parse goal, strictness and evaluation phase."
    );
  if (
    /prop-desc|descriptor|has an own property|not configurable|\/(?:length|name)\.js/.test(r.id + " " + log)
  )
    return issue(
      "P2",
      "test262.descriptor",
      "Review the builtin property descriptors exposed by the JS engine."
    );
  return issue(
    "P1",
    "test262." + builtin,
    "Compare the " + builtin + " intrinsic in a standalone script before assigning an engine fix."
  );
}

// Trace a failed value assertion to the operation under test. These buckets
// stay provisional until the public behavior has been reduced.
function assertion(a, id) {
  const p = ["diagnostics", "repl", "console", "test_runner", "tty", "util"].includes(a) ? "P2" : "P1";
  // File names are a last resort. Constrain ambiguous words to the relevant
  // family. For example, "port-" also occurs in import, export and support.
  const http = ["http", "http2", "https"].includes(a);
  const network = http || ["child_process", "cluster", "tls", "dns", "dgram", "net"].includes(a);
  const rules = [
    [
      /header|trailers?|writehead|content-length|cookies?|rfc-9113|status-code|response-splitting|transfer-encoding/,
      "http.fields",
      "Compare wire headers, trailers, status fields, validation and duplicate values.",
      http,
    ],
    [
      /certificate|cert-|keylog|ca-cert|tls-ca-|alpn|tls-sni|cipher|altname|servername|secure-context/,
      "tls.context",
      "Check certificate fixtures, context options and negotiated protocol.",
      ["https", "tls", "http2"].includes(a),
    ],
    [
      /abort|cancel|signal|timeout|keep-?alive|unref|destroy|disconnect|close[-.]|shutdown/,
      "lifecycle.close",
      "Trace cancellation, unref, close order and remaining active handles.",
    ],
    [
      /message-?port|post-?message|transfer(?!-encoding)|message-?channel|clone|serialization|deserialize/,
      "clone.transfer",
      "Compare brands, ownership, detach state, delivery order and clone errors.",
    ],
    [
      /backpressure|high-?water|buffersize|drain|flush|byteswritten|bytesread|writev/,
      "stream.flow",
      "Compare queue depth, watermarks, byte counts and callback ordering.",
      network || ["stream", "zlib", "web"].includes(a),
    ],
    [
      /whatwg-url|urlsearchparams/,
      "url.parameters",
      "Preserve UTF-16 key order, parameter iteration and linked URL updates.",
      a === "url" && /searchparams/.test(id),
    ],
    [/whatwg-url/, "url.parse", "Check WHATWG parsing, setters, file URLs and blob origin."],
    [
      /symlink|realpath|path-|fileurl|pathbuffer|cwd-|readdir|readlink/,
      "path.resolve",
      "Check base, separators, symlink traversal, encoding and returned path.",
    ],
    [
      /listen(?!er)|socket|lookup|connect|address|host-|[-_]port[-.]|reuseport|autoselect/,
      "socket.setup",
      "Compare lookup family, endpoint selection, reuse flags and connection state.",
      network,
    ],
    [
      /exports?|require-|import-|module-|esm-|loader|resolve-/,
      "module.graph",
      "Compare entry format, export conditions, resolver and module identity.",
      ["module", "vm", "repl", "test_runner"].includes(a),
    ],
    [
      /stdin|stdout|stderr|stdio|exec-|fork-|spawn|shell|argv/,
      "child.stdio",
      "Capture child arguments, stdio descriptors, output and close status.",
    ],
    [
      /callback|emit|listener|async-|promise|tick-|timers?|interval/,
      "events.order",
      "Compare callback delivery, context, scheduling and relative order.",
      !["crypto", "webcrypto"].includes(a),
    ],
    [
      /warning|message-|stack-|inspect|repr|debug|output|deprecat/,
      "diagnostics.output",
      "Compare warning, inspection and diagnostic formatting.",
    ],
    [
      /read-|write-|writefile|readfile|file-|fd-|truncate|copy|chmod|stat-|^test-fs/,
      "fs.operations",
      "Compare file contents, metadata, descriptor state and error timing.",
      a === "fs" || (a === "http2" && /file-|fd-/.test(id)),
    ],
  ];
  const match = rules.find(([pattern, , , applies]) => applies !== false && pattern.test(id));
  return match
    ? issue(match[1] === "diagnostics.output" ? "P2" : p, match[1], match[2])
    : issue(
        p,
        a + ".assertion",
        "Reduce the first failing " + a + " assertion. Compare values and effects before merging causes."
      );
}

function upstream(r, log) {
  const a = area(r);
  const name = r.id.split("/").at(-1);
  if (name === "test-buffer-sharedarraybuffer.js" && log.includes("first argument must be"))
    return observed("P1", ...contracts["buffer/boundary/shared-view"]);
  if (
    ["test-http-outgoing-finish.js", "test-http-outgoing-message-capture-rejection.js"].includes(name) &&
    ["signal", "timeout"].includes(r.status)
  )
    return issue("P1", ...contracts["http/boundary/response-pressure"]);
  if (r.status === "unsupported-flag") {
    const flags = r.flags.join(" ");
    if (/--expose-internals|--(?:expose[-_]gc|allow-natives-syntax|v8-|trace-gc)/.test(flags))
      return blocked("flags.internals", "Extract a public assertion without the V8 or Node private switch.");
    if (/--(?:experimental-)?permission|--allow-/.test(flags))
      return blocked("flags.permission", "Scope the Node permission model before running these options.");
    if (/--(?:experimental-)?(?:loader|vm-modules|require-module|import|default-type)/.test(flags))
      return blocked("flags.loader", "Provide equivalent module loader flags or an unflagged public probe.");
    return blocked("flags.cli", "Match the requested CLI switches before comparing the assertion.");
  }
  if (r.status === "skip") {
    const feature = /inspector/i.test(log)
      ? "inspector"
      : /single executable/i.test(log)
        ? "sea"
        : /Amaro/.test(log)
          ? "typescript"
          : /crypto/i.test(log)
            ? "crypto"
            : "capability";
    return blocked(
      "skip." + feature,
      "Check the feature gate. A skipped assertion does not establish compatibility."
    );
  }
  if (r.status === "signal") {
    if (name === "test-signal-handler.js")
      return observed(
        "P1",
        "process.signal",
        "Deliver registered SIGUSR1 handlers instead of taking the default action."
      );
    if (name === "test-zlib-brotli-16GB.js") return issue("P1", ...contracts["brotli-flow/contracts"]);
    if (name === "test-child-process-stdio-big-write-end.js")
      return issue("P1", ...contracts["child_process/backpressure"]);
    return issue(
      "P1",
      a + ".signal",
      "Identify the source of the signal and check signal/exit semantics under resource limits."
    );
  }
  if (r.status === "test-count")
    return blocked("runner.count", "Compare registered test counts before accepting an exit status.");
  if (r.status === "failed" && r.prerequisite)
    return blocked("internal.binding", "Replace assertions on private state with a public behavior probe.");
  if (
    /bind-twice|reuseport|bind-shared-ports|server-try-ports/.test(name) &&
    /EADDRINUSE|Address already in use/.test(log)
  )
    return issue(
      "P1",
      "socket.reuse",
      "Check explicit address conflicts, reuse options and the corresponding error code."
    );
  const missing = /Cannot find (?:module|package) ['"](?:node:)?([^'"]+)/.exec(log)?.[1];
  if (missing && /^(?:internal\/|_)/.test(missing))
    return blocked(
      "internal.module",
      "Replace the private Node module dependency with a public behavior probe."
    );
  if (
    /EAGAIN.*spawn|spawn .*EAGAIN|Resource temporarily unavailable|Address already in use|EADDRINUSE|read-only file system|EROFS|Temporary failure in name resolution/.test(
      log
    )
  )
    return blocked(
      "environment.resource",
      "Isolate port, permission, DNS and process limits before assigning a runtime fix."
    );
  if (
    /Cannot find module .*build\/(?:Release|Debug)|Cannot find module .*(?:\/tools\/|\/deps\/)|ENOENT.*<node>\/(?:tools|deps|doc)\//.test(
      log
    )
  )
    return blocked("environment.fixture", "Install the upstream fixture or build dependency and retry.");
  if (missing && /^(domain|punycode|sys|test\/reporters|trace_events)$/.test(missing))
    return absentModule(missing);
  // These switches were passed by a child spawned by the test. The parent
  // used its declared flags, so this is distinct from an unsupported header.
  const flag = /(?:Unknown command:|bad option:|^unrecognized option:)\s*(-{1,2}[\w-]+)/im.exec(log)?.[1];
  if (flag) {
    if (
      /^--(?:snapshot-|build-snapshot|experimental-sea-config|expose-|harmony-|stack-size|use-largepages)/.test(
        flag
      )
    )
      return issue(
        "P2",
        "cli.engine",
        "Document engine-specific child switches separately from supported CLI options."
      );
    if (/^--(?:trace-|stack-trace-limit)/.test(flag))
      return issue("P2", "cli.trace", "Compare tracing flags and stderr separately from normal execution.");
    if (
      /^(?:-r|--(?:require|entry-url|input-type|preserve-symlinks|loader|experimental-(?:require-module|loader|import-meta-resolve|print-required-tla)))$/.test(
        flag
      )
    )
      return issue(
        "P1",
        "cli.loader",
        "Check entry selection, preloads and loader flags passed through process.execPath."
      );
    if (/^(?:-[ip]|--interactive|--print|--test)$/.test(flag))
      return issue("P2", "cli.tools", "Scope interactive, print and test modes invoked by child processes.");
    return issue(
      "P1",
      "cli.options",
      "Check child process.execPath arguments and map the unsupported public Node option."
    );
  }
  if (/process\.(?:binding|_linkedBinding)|internalBinding is not|primordials is not defined/.test(log))
    return blocked(
      "internal.binding",
      "Replace private bindings or primordials with an observable public assertion."
    );
  if (
    /^(?:test-)?(?:snapshot|startup-snapshot|v8-|heap-prof|heap-snapshot|inspector|trace-events|node-output-|prof-|debugger)/.test(
      name
    )
  )
    return issue(
      "P2",
      "diagnostics.engine",
      "Separate V8 diagnostics and snapshot requirements from public API results."
    );
  if (r.status === "timeout") {
    const type = [
      "http",
      "https",
      "tls",
      "http2",
      "net",
      "dgram",
      "cluster",
      "stream",
      "web",
      "zlib",
    ].includes(a)
      ? "io"
      : ["process", "child_process", "worker", "async_hooks", "timers"].includes(a)
        ? "lifecycle"
        : "completion";
    const actions = {
      io: "Trace pending I/O, finish/end callbacks, connection teardown and referenced handles.",
      lifecycle: "Trace IPC, message delivery, timers, child exit and outstanding references.",
      completion: "Check outstanding jobs, callbacks and the final active handle at the deadline.",
    };
    return issue("P1", "timeout." + type, actions[type]);
  }
  if (
    missing ||
    /Package import specifier .* is not defined|Error resolving module|Cannot resolve (?:module|package)/i.test(
      log
    )
  )
    return issue(
      "P1",
      "module.resolve",
      "Check specifier resolution, package boundaries and CJS/ESM caches."
    );
  if (a === "async_hooks" && /No resource object|No such asyncId/.test(log))
    return issue(
      "P1",
      "async_hooks.resources",
      "Check public context propagation separately from V8-specific resource identities."
    );
  if (/The ciphers option is not supported|ERR_TLS_OPTION_NOT_SUPPORTED/.test(log))
    return issue(
      "P1",
      "tls.options",
      "Check public TLS option support and the error returned for unsupported configurations."
    );
  if (
    a === "crypto" &&
    /RSA key generation failed|Unsupported (?:cipher|key type)|must be a single PEM block/i.test(log)
  )
    return issue(
      "P1",
      "crypto.options",
      "Compare accepted key formats and option errors. Review intentional provider restrictions before assigning a fix."
    );
  if (/Error converting from js|Error calling function with/i.test(log))
    return issue(
      "P1",
      "arguments.coercion",
      "Validate JS overloads and optional arguments before converting values at the native boundary."
    );
  if (/Missing expected (?:exception|rejection)/i.test(log))
    return issue(
      "P1",
      "arguments.missing-error",
      "Verify required errors, including throw versus rejection, before any side effects."
    );
  if (/Got unwanted (?:exception|rejection)/i.test(log))
    return issue(
      "P1",
      "errors.unexpected",
      "Check why a successful operation is rejected. Compare the first failing callback and its arguments."
    );
  if (/class constructors must|is not a constructor/i.test(log))
    return issue(
      "P1",
      "api.constructor",
      "Verify call, new and subclass behavior and whether legacy function-style construction is supported."
    );
  if (/no setter for property/i.test(log))
    return issue("P1", "api.setter", "Compare writable properties, setters and inherited assignments.");
  if (
    /Mismatched .* function calls|function should not have been called|mustNotCall|was expected to be called|did not fire/.test(
      log
    )
  )
    return issue(
      "P1",
      "events.count",
      "Check missing or repeated callbacks and the order of completion, error and close."
    );
  if (/cannot convert .* to|must be of type|ERR_INVALID_ARG|ERR_OUT_OF_RANGE/i.test(log))
    return issue(
      "P1",
      "arguments.validation",
      "Match overloads, coercion, rejection timing and argument bounds."
    );
  if (/cannot read property .* of (?:undefined|null)/i.test(log))
    return issue(
      "P1",
      "api.receiver",
      "Locate the absent receiver. Check private fields, object initialization and method return values."
    );
  if (
    /not a function|not (?:yet )?(?:implemented|supported)|not available|unsupported (?:key type|cipher|protocol)|not defined/i.test(
      log
    )
  )
    return issue(
      "P1",
      "api.call",
      "Check the missing method, receiver, constructor mode or unsupported option."
    );
  if (
    /invalid peer certificate|tls handshake|ALPN|SSL routines|certificate verify|unable to get.*certificate/i.test(
      log
    )
  )
    return issue(
      "P1",
      "tls.negotiation",
      "Check trust fixtures, SNI and ALPN negotiation against the same peer."
    );
  if (
    /socket hang up|connection (?:reset|refused|closed)|transport is not attached|broken pipe|operation was canceled|tcp connect error|socket is closed/i.test(
      log
    )
  )
    return issue(
      "P1",
      "socket.lifecycle",
      "Inspect peer setup, shutdown and transport ownership before the first socket error."
    );
  if (/^\+\s+code: ['"](?:[A-Z_]+)['"]/m.test(log))
    return issue(
      "P1",
      "errors.code",
      "Compare the machine-readable error code and thrown type before adjusting the message."
    );
  if (
    /The input did not match|stderr did not match|Expected .*Error.* but got|error message|^[+-]\s+message:|stack trace|stacktrace|operator: 'match'/m.test(
      log
    )
  )
    return issue(
      "P2",
      "errors.format",
      "Compare error class, code, message, stack and CLI diagnostics independently."
    );
  if (/process terminated with status|child process exited|exit code .*expected/i.test(log))
    return issue(
      "P1",
      "process.status",
      "Preserve child executable, signals, stdout, stderr and expected exit status."
    );
  if (/"Exception generated by QuickJS"|\[uninitialized\]/.test(log))
    return issue(
      "P1",
      "runtime.exception",
      "Capture the original JS exception and stack at the host boundary."
    );
  if (
    /SyntaxError|Unexpected token|unexpected end|not an exported|does not provide an export|ERR_MODULE|ERR_REQUIRE|unsupported file extension/i.test(
      log
    )
  )
    return issue(
      "P1",
      "module.evaluate",
      "Check script goal, resolution, export binding and evaluation order."
    );
  if (a === "async_hooks")
    return issue(
      "P1",
      "async_hooks.resources",
      "Check public context propagation separately from V8-specific resource identities."
    );
  return assertion(a, name);
}

function absentModule(name) {
  if (name === "test/reporters") return observed("P2", ...contracts["test/contracts"].slice(0, 2));
  return observed(
    "P2",
    "module." + name,
    "Resolve node:" +
      name +
      " consistently across require, import and getBuiltinModule, or document the exclusion."
  );
}
export function classify(r) {
  // A harness pass, skip or timeout can mask a dying descendant. Only
  // attribute diagnostics from the candidate, never the Node control.
  const candidate = r.lexe;
  const candidateLog = candidate && [candidate.fault, candidate.stderr, candidate.stdout].filter(Boolean).join("\n");
  if (candidate?.native || nativeDiagnostic(candidateLog))
    return issue("P0", "native.diagnostic", "Isolate the child or host diagnostic even if the parent timed out.");
  if ((candidate?.code === 0 || r.status === "pass") && (candidate?.jobError || jobDiagnostic(candidateLog)))
    return issue("P0", "process.job-error", "Check for a dropped uncaught exception and side effects after failure.");
  if (r.status === "pass" && (candidate?.signal || r.kind === "interop")) {
    const fatal = fatalCase(r);
    if (fatal) return fatal;
  }
  if (r.status === "pass")
    return {
      priority: "pass",
      group: "pass",
      confidence: "matched",
      action: "",
    };
  if (r.status.startsWith("baseline-")) {
    if (r.kind === "test262" && r.id.includes("/Temporal/"))
      return blocked("baseline.temporal", "Replay this historical observation with the Test262 assertion runner.");
    if (r.kind === "test262")
      return blocked(
        "baseline.language",
        "Review the pinned engine feature and the Test262 host requirements."
      );
    if (r.kind === "wpt")
      return blocked(
        "baseline.web",
        "Check browser helpers, WPT dependencies and the Node web implementation."
      );
    if (r.kind === "behavior" && r.id.startsWith("fs/readdir/"))
      return blocked(
        "baseline.readdir",
        "Node did not complete the recursive callback with Buffer encoding."
      );
    return blocked(r.status, "Resolve or exclude the Node control before comparing Lexe.");
  }
  if (["platform-skip", "registration-blocked", "host-blocked", "launch-error"].includes(r.status))
    return blocked(r.status, "Review platform constraints, host support or suite registration.");
  if (r.kind === "safety") {
    return issue(
      "P0", r.group, "Inspect the independent " + r.boundary + " observation and both exits.",
      r.status === "diff" ? "observed" : "candidate"
    );
  }
  const fatal = fatalCase(r);
  if (fatal) return fatal;
  const log = diagnostic(r);
  if (r.kind === "upstream") return upstream(r, log);
  if (r.kind === "test262") return language(r, log);
  if (r.kind === "wpt") return wpt(r, log);
  if (r.status !== "diff")
    return issue(
      "P1",
      area(r) + "." + r.status,
      "Reproduce the failed probe with its control and inspect termination."
    );
  if (r.kind === "surface") {
    if (r.diff.some((d) => d.key === "import" && d.actual?.error)) return absentModule(area(r));
    if (r.diff.some((d) => d.key.startsWith("esm.") && d.type === "missing"))
      return observed(
        "P2",
        "surface.exports",
        "Verify missing named exports and identify supported public entry points."
      );
    return observed(
      "P2",
      "surface.descriptors",
      "Check own vs inherited members and property flags before changing the public surface."
    );
  }
  if (r.kind === "behavior") return behavior(r);
  if (r.kind === "interop") return interop(r);
  throw Error("Unknown lane " + r.kind);
}
