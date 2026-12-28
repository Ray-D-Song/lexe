// Color capability is a property of the supplied environment. The helpers
// also work directly on WriteStream.prototype, without a file descriptor.
(proto => {
  let warned = false;
  function getColorDepth(env = globalThis.process?.env ?? {}) {
    if (env.FORCE_COLOR !== undefined) {
      const level = env.FORCE_COLOR;
      const depth = level === "3" ? 24 : level === "2" ? 8 :
        ["1", "", "true"].includes(level) ? 4 : 1;
      if (depth > 1 && !warned) {
        const disabled = ["NODE_DISABLE_COLORS", "NO_COLOR"].filter(k => env[k] !== undefined);
        if (disabled.length) {
          warned = true;
          globalThis.process?.emitWarning?.(
            `The '${disabled.join("' and '")}' env is ignored due to the 'FORCE_COLOR' env being set.`,
            "Warning"
          );
        }
      }
      return depth;
    }
    if (env.NO_COLOR !== undefined || env.NODE_DISABLE_COLORS !== undefined || env.TERM === "dumb")
      return 1;
    if (globalThis.process?.platform === "win32") {
      const [major,, build] = require("node:os").release().split(".").map(Number);
      return major >= 10 && build >= 14931 ? 24 : major >= 10 && build >= 10586 ? 8 : 4;
    }
    if (env.TMUX) return 24;
    const has = k => Object.hasOwn(env, k);
    if (has("TF_BUILD") && has("AGENT_NAME")) return 4;
    if (has("CI")) {
      for (const ci of ["APPVEYOR", "BUILDKITE", "CIRCLECI", "DRONE", "GITEA_ACTIONS",
                         "GITHUB_ACTIONS", "GITLAB_CI", "TRAVIS"])
        if (has(ci)) return /^(CIRCLECI|GITEA_ACTIONS|GITHUB_ACTIONS)$/.test(ci) ? 24 : 8;
      return env.CI_NAME === "codeship" ? 8 : 1;
    }
    if ("TEAMCITY_VERSION" in env) {
      const [major, minor] = String(env.TEAMCITY_VERSION).split(".");
      return +major >= 10 || (+major === 9 && +minor > 0) ? 4 : 1;
    }
    switch (env.TERM_PROGRAM) {
      case "Apple_Terminal": return 8;
      case "iTerm.app": return !env.TERM_PROGRAM_VERSION || /^[012]\./.test(env.TERM_PROGRAM_VERSION) ? 8 : 24;
      case "HyperTerm":
      case "MacTerm": return 24;
    }
    if (env.COLORTERM === "truecolor" || env.COLORTERM === "24bit") return 24;
    const term = env.TERM || "";
    if (term.includes("truecolor") || /^(mosh|terminator|xterm-kitty|rxvt-unicode-24bit)$/i.test(term))
      return 24;
    if (term.startsWith("xterm-256")) return 8;
    if (env.COLORTERM || /ansi|color|linux|direct|^(rxvt|screen|xterm|vt100|vt220|con\d*x\d)/i.test(term))
      return 4;
    return /^(console|cons25|cygwin|dtterm|eterm|gnome|hurd|jfbterm|konsole|kterm|mlterm|putty|st)$/i.test(term) ? 4 : 1;
  }

  function hasColors(count, env) {
    if (env === undefined && (count === undefined || (count !== null && typeof count === "object"))) {
      env = count;
      count = 16;
    }
    if (typeof count !== "number") {
      const received = count == null ? String(count) :
        typeof count === "object" ? "an instance of " + (count.constructor?.name ?? "Object") :
        typeof count === "function" ? "function " + count.name :
        `type ${typeof count} (${typeof count === "string" ? "'" + count + "'" : String(count)})`;
      throw Object.assign(new TypeError('The "count" argument must be of type number. Received ' + received),
        { code: "ERR_INVALID_ARG_TYPE" });
    }
    if (!Number.isSafeInteger(count) || count < 2) {
      const range = Number.isInteger(count) ? ">= 2 && <= 9007199254740991" : "an integer";
      throw Object.assign(new RangeError(`The value of "count" is out of range. It must be ${range}. Received ${count}`),
        { code: "ERR_OUT_OF_RANGE" });
    }
    return count <= 2 ** getColorDepth(env);
  }

  Object.assign(proto, { getColorDepth, hasColors });
})
