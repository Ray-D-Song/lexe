// SPDX-License-Identifier: Apache-2.0
import { Transform } from "node:stream";
import { inspect, types } from "node:util";

type Event = { type: string; data: Record<string, any> };
type Source = AsyncIterable<Event>;

function indent(data: Event["data"]) {
  return "    ".repeat(data.nesting ?? 0);
}

function result(type: string) {
  return type === "test:pass" || type === "test:fail";
}

function failureText(data: Event["data"]) {
  const failure = data.details.error;
  const error = failure?.code === "ERR_TEST_FAILURE" && failure.cause ? failure.cause : failure;
  const detail = types.isNativeError(error) && Object.keys(error).length
    ? inspect(error, { customInspect: false, getters: false })
    : error?.stack ?? error?.message ?? "";
  return "✖ " + data.name + "\n" + detail + "\n";
}

export async function* dot(source: Source) {
  let column = 0;
  const failures: string[] = [];
  for await (const { type, data } of source) {
    if (!result(type) || data.details.type === "suite") continue;
    if (type === "test:fail" && !data.todo) failures.push(failureText(data));
    yield data.skip ? "-" : data.todo ? "X" : type === "test:pass" ? "." : "X";
    if (++column === 80) {
      yield "\n";
      column = 0;
    }
  }
  if (column) yield "\n";
  if (failures.length) yield "Failed tests:\n" + failures.join("\n");
}

export async function* tap(source: Source) {
  yield "TAP version 13\n";
  for await (const { type, data } of source) {
    const prefix = indent(data);
    const name = data.name?.replace(/[\n\r#]/g, (c: string) => (c === "#" ? "\\#" : " "));
    if (type === "test:start") {
      yield `${prefix}# Subtest: ${name}\n`;
    } else if (result(type)) {
      const mark = data.skip ? "SKIP" : data.todo ? "TODO" : "";
      const reason = data.skip || data.todo;
      const directive = mark ? " # " + mark + (typeof reason === "string" ? " " + reason : "") : "";
      yield `${prefix}${type === "test:fail" ? "not " : ""}ok ${data.testNumber} - ${name}${directive}\n`;
      const details = data.details;
      const lines = ["---", "duration_ms: " + details.duration_ms];
      if (details.error) {
        const quote = (value: string) => "'" + value.replaceAll("'", "''").replaceAll("\n", "\\n") + "'";
        lines.push("error: " + quote(details.error.message), "code: " + quote(details.error.code));
        const frames = details.error.stack?.split("\n").filter((line: string) => /^\s+at /.test(line));
        if (frames?.length) {
          lines.push("stack: |-");
          for (const frame of frames) lines.push("  " + frame.trim().slice(3));
        }
      }
      lines.push("...");
      yield lines.map((line) => prefix + "  " + line + "\n").join("");
    } else if (type === "test:plan") yield prefix + "1.." + data.count + "\n";
    else if (type === "test:diagnostic" || type === "test:stdout" || type === "test:stderr") {
      yield String(data.message)
        .trimEnd()
        .split("\n")
        .map((line) => prefix + "# " + line + "\n")
        .join("");
    }
  }
}

function specFormatter() {
  const failures: string[] = [];
  let pending: Event["data"] | undefined;
  return ({ type, data }: Event) => {
    if (type === "test:stdout" || type === "test:stderr") return data.message;
    if (type === "test:diagnostic" && !data.summary) return indent(data) + "ℹ " + data.message + "\n";
    if (type === "test:summary" && !data.file) {
      const c = data.counts;
      const totals = [
        "tests " + c.tests,
        "suites " + c.suites,
        "pass " + c.passed,
        "fail " + c.failed,
        "cancelled " + c.cancelled,
        "skipped " + c.skipped,
        "todo " + c.todo,
        "duration_ms " + data.duration_ms,
      ]
        .map((line) => "ℹ " + line + "\n")
        .join("");
      return totals + (failures.length ? "\n✖ failing tests:\n\n" + failures.join("\n") : "");
    }
    if (type === "test:start") {
      const parent = pending;
      pending = data;
      if (parent && data.nesting > parent.nesting) return indent(parent) + "▶ " + parent.name + "\n";
    } else if (result(type)) {
      pending = undefined;
      const icon = data.skip || data.todo ? "﹣" : type === "test:pass" ? "✔" : "✖";
      if (icon === "✖" && data.details.error?.failureType !== "subtestsFailed") failures.push(failureText(data));
      return indent(data) + icon + " " + data.name + " (" + data.details.duration_ms + "ms)\n";
    }
  };
}

// compose() accepts either a transform instance or an iterable transform.
export function spec(source?: Source) {
  const specLine = specFormatter();
  if (source)
    return (async function* () {
      for await (const event of source) {
        const line = specLine(event);
        if (line) yield line;
      }
    })();
  return new Transform({
    objectMode: true,
    transform(event: Event, _encoding, callback) {
      callback(null, specLine(event));
    },
  });
}

function xml(value: string) {
  return value.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;").replaceAll('"', "&quot;");
}

export async function* junit(source: Source) {
  yield '<?xml version="1.0" encoding="utf-8"?>\n<testsuites>\n<testsuite>\n';
  for await (const { type, data } of source) {
    if (type === "test:diagnostic" && data.summary) {
      yield "<!-- " + data.message + " -->\n";
      continue;
    }
    if (!result(type) || data.details.type === "suite") continue;
    const message = data.details.error?.message;
    const status = data.skip || data.todo ? "<skipped/>" : message ? `<failure message="${xml(message)}"/>` : "";
    yield `<testcase name="${xml(data.name)}" time="${data.details.duration_ms / 1000}">${status}</testcase>\n`;
  }
  yield "</testsuite>\n</testsuites>\n";
}

function coverageRecord({ type, data }: Event) {
  if (type !== "test:coverage") return "";
  const lines: string[] = [];
  for (const file of data.summary.files) {
    lines.push("TN:", "SF:" + file.path);
    for (const line of file.lines) lines.push(`DA:${line.line},${line.count}`);
    lines.push(`LF:${file.totalLineCount}`, `LH:${file.coveredLineCount}`, "end_of_record");
  }
  return lines.length ? lines.join("\n") + "\n" : "";
}

export function lcov(source?: Source) {
  if (source)
    return (async function* () {
      for await (const event of source) {
        const record = coverageRecord(event);
        if (record) yield record;
      }
    })();
  return new Transform({
    writableObjectMode: true,
    transform(event: Event, _encoding, callback) {
      callback(null, coverageRecord(event));
    },
  });
}

export default Object.defineProperties({}, {
  dot: { configurable: true, enumerable: true, get: () => dot },
  tap: { configurable: true, enumerable: true, get: () => tap },
  junit: { configurable: true, enumerable: true, get: () => junit },
  spec: { configurable: true, enumerable: true, value: spec },
  lcov: { configurable: true, enumerable: true, value: lcov },
});
