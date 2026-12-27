// SPDX-License-Identifier: Apache-2.0
import { Transform } from "node:stream";

type Event = { type: string; data: Record<string, any> };
type Source = AsyncIterable<Event>;

function indent(data: Event["data"]) {
  return "    ".repeat(data.nesting ?? 0);
}

function result(type: string) {
  return type === "test:pass" || type === "test:fail";
}

export async function* dot(source: Source) {
  let column = 0;
  for await (const { type, data } of source) {
    if (!result(type) || data.details.type === "suite") continue;
    yield data.skip ? "-" : data.todo ? "X" : type === "test:pass" ? "." : "X";
    if (++column === 80) {
      yield "\n";
      column = 0;
    }
  }
  if (column) yield "\n";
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
      if (details.error) lines.push("error: " + JSON.stringify(details.error.message));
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

function specLine({ type, data }: Event) {
  if (type === "test:stdout" || type === "test:stderr") return data.message;
  if (type === "test:diagnostic" && !data.summary) return indent(data) + "ℹ " + data.message + "\n";
  if (type === "test:summary") {
    const c = data.counts;
    return [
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
  }
  if (result(type)) {
    const icon = data.skip || data.todo ? "﹣" : type === "test:pass" ? "✔" : "✖";
    const error = data.details.error;
    return (
      indent(data) +
      icon +
      " " +
      data.name +
      " (" +
      data.details.duration_ms +
      "ms)\n" +
      (error ? (error.stack ?? error.message) + "\n" : "")
    );
  }
}

// compose() accepts either a transform instance or an iterable transform.
export function spec(source?: Source) {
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

export async function* lcov(source: Source) {
  for await (const { type, data } of source) {
    if (type !== "test:coverage") continue;
    for (const file of data.summary.files) {
      yield "TN:\nSF:" + file.path + "\n";
      for (const line of file.lines) yield `DA:${line.line},${line.count}\n`;
      yield `LF:${file.totalLineCount}\nLH:${file.coveredLineCount}\nend_of_record\n`;
    }
  }
}

export default { dot, tap, spec, junit, lcov };
