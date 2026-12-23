#!/usr/bin/env node
// node compat/opencode/check.mjs /path/to/opencode-built-with-lexe [/path/to/opencode-built-with-node]
// Requires a compatible OpenCode CLI, Node 24+ as host, and python3 on macOS / Linux.
// Only a synthetic local HTTP endpoint is configured. The sole tool request reads a disposable fixture.
import { spawn, execFileSync } from "node:child_process";
import { createServer } from "node:http";
import { once } from "node:events";
import { writeFileSync, mkdtempSync, realpathSync, mkdirSync, rmSync } from "node:fs";
import { join, basename } from "node:path";
import { tmpdir } from "node:os";
const binaries = process.argv.slice(2).map((p) => realpathSync(p));
if (!binaries.length || process.platform === "win32")
  throw Error("Pass one or more compiled OpenCode binaries on a Unix host.");
const python = execFileSync("python3", ["-c", "import sys;print(sys.executable)"], {
  encoding: "utf8",
}).trim();
// Node spawn uses a socket for "pipe" on Unix. Exercise the CLI with an actual
// FIFO or PTY so its fstat and isTTY branches run exactly as in a shell.
const host = [
  "import os, subprocess, sys",
  "mode=sys.argv[1]",
  'if mode=="tty-read":',
  "    master,source=os.openpty()",
  'elif mode=="no-stdin":',
  "    source=os.open(os.devnull,os.O_RDONLY)",
  "else:",
  "    source,w=os.pipe()",
  '    os.write(w,b"PIPE_PROBE_8291\\n")',
  "    os.close(w)",
  "result=subprocess.run(sys.argv[2:], stdin=source)",
  "sys.exit(result.returncode if result.returncode>=0 else 128-result.returncode)",
].join("\n");
async function probe(bin, mode) {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "lexe-oc-probe-")));
  const dir = join(root, "workspace");
  for (const name of ["workspace", "home", "cache", "data", "state", "config", "tmp"])
    mkdirSync(join(root, name));
  const inputFile = join(dir, "fixture.txt");
  const tool = mode === "tty-read";
  const piped = mode.startsWith("pipe");
  const prompt = tool ? "Read fixture.txt in this directory" : "Show a short greeting";
  const config = join(root, "model.json");
  writeFileSync(inputFile, "LEXE_LOCAL_FILE_4281\n");
  let step = 0;
  const requests = [];
  const server = createServer(async (req, res) => {
    let raw = "";
    for await (const b of req) raw += b;
    let b;
    try {
      b = JSON.parse(raw);
    } catch {
      b = {};
    }
    const names = b.tools?.map((x) => x.function?.name) || [];
    const isToolRequest =
      tool && names.includes("read") && !b.messages?.some((m) => m.role === "tool");
    const toolReturn = b.messages?.some(
      (m) => m.role === "tool" && JSON.stringify(m).includes("LEXE_LOCAL_FILE_4281")
    );
    step++;
    const input = JSON.stringify(b.messages?.filter((m) => m.role === "user") || []);
    requests.push({
      url: req.url,
      stream: b.stream,
      hasArgument: input.includes(prompt),
      hasPipeInput: input.includes("PIPE_PROBE_8291"),
      toolReturned: !!toolReturn,
    });
    if (step > 6) {
      res.writeHead(400);
      res.end("too many requests");
      return;
    }
    const meta = {
      id: "chatcmpl-probe-" + step,
      object: "chat.completion.chunk",
      created: Math.floor(Date.now() / 1000),
      model: "test-model",
    };
    const answer = toolReturn ? "TOOL MATCH OK" : "LEXE MOCK OK";
    const usage = { prompt_tokens: 32, completion_tokens: 3, total_tokens: 35 };
    if (!b.stream) {
      res.writeHead(200, { "Content-Type": "application/json" });
      res.end(
        JSON.stringify({
          ...meta,
          object: "chat.completion",
          choices: [
            {
              index: 0,
              message: { role: "assistant", content: answer },
              finish_reason: "stop",
            },
          ],
          usage,
        })
      );
      return;
    }
    res.writeHead(200, {
      "Content-Type": "text/event-stream",
      "Cache-Control": "no-cache",
      Connection: "close",
    });
    function emit(delta, reason = null) {
      res.write(
        "data: " +
          JSON.stringify({
            ...meta,
            choices: [{ index: 0, delta, finish_reason: reason }],
            usage: null,
          }) +
          "\n\n"
      );
    }
    if (isToolRequest) {
      emit({
        role: "assistant",
        tool_calls: [
          {
            index: 0,
            id: "call_probe",
            type: "function",
            function: { name: "read", arguments: "" },
          },
        ],
      });
      emit({
        tool_calls: [
          {
            index: 0,
            function: { arguments: JSON.stringify({ path: inputFile }) },
          },
        ],
      });
      emit({}, "tool_calls");
    } else {
      emit({ role: "assistant", content: answer.slice(0, 5) });
      await new Promise((resolve) => setTimeout(resolve, 260));
      emit({ content: answer.slice(5) });
      emit({}, "stop");
    }
    res.write("data: " + JSON.stringify({ ...meta, choices: [], usage }) + "\n\n");
    res.end("data: [DONE]\n\n");
  });
  try {
    server.listen(0, "127.0.0.1");
    await once(server, "listening");
    const baseURL = "http://127.0.0.1:" + server.address().port + "/v1";
    writeFileSync(
      config,
      JSON.stringify({
        update: "disable",
        model: "test/test-model",
        providers: {
          test: {
            name: "test",
            package: "aisdk:@ai-sdk/openai-compatible",
            settings: { apiKey: "test-key", baseURL },
            models: {
              "test-model": {
                name: "Test Model",
                capabilities: {
                  tools: true,
                  input: ["text"],
                  output: ["text"],
                },
                cost: { input: 0, output: 0 },
                limit: { context: 100000, output: 10000 },
              },
            },
          },
        },
      })
    );
    const env = {
      PATH: "/usr/bin:/bin:/usr/sbin:/sbin",
      TMPDIR: join(root, "tmp") + "/",
      HOME: join(root, "home"),
      XDG_CACHE_HOME: join(root, "cache"),
      XDG_DATA_HOME: join(root, "data"),
      XDG_STATE_HOME: join(root, "state"),
      XDG_CONFIG_HOME: join(root, "config"),
      OPENCODE_CONFIG: config,
      OPENCODE_FLAGS: tool ? "-full_codemode" : "",
      OPENCODE_DISABLE_MODELS_FETCH: "1",
      OPENCODE_DISABLE_AUTOUPDATE: "1",
      OPENCODE_DISABLE_DEFAULT_PLUGINS: "1",
      OPENCODE_DISABLE_LSP_DOWNLOAD: "1",
      OPENCODE_DISABLE_PLUGIN_AUTO_INSTALL: "1",
      OPENCODE_DISABLE_FILEWATCHER: "1",
      OPENCODE_DISABLE_PROJECT_CONFIG: "1",
    };
    const args = [
      "run",
      "--standalone",
      "--format",
      "json",
      "--title",
      "Local probe",
      "--model",
      "test/test-model",
    ];
    if (mode !== "pipe-only") args.push(prompt);
    const p = spawn(python, ["-c", host, mode, bin, ...args], {
      cwd: dir,
      env,
      stdio: ["ignore", "pipe", "pipe"],
      detached: true,
    });
    let expired = false,
      stdout = "",
      stderr = "";
    const timer = setTimeout(() => {
      expired = true;
      try {
        process.kill(-p.pid, "SIGKILL");
      } catch {}
    }, 65000);
    p.stdout.setEncoding("utf8").on("data", (b) => {
      stdout += b;
    });
    p.stderr.setEncoding("utf8").on("data", (b) => {
      stderr += b;
    });
    let code;
    try {
      [code] = await once(p, "close");
    } finally {
      clearTimeout(timer);
    }
    const messages = stdout.split("\n").flatMap((s) => {
      try {
        return [JSON.parse(s)];
      } catch {
        return [];
      }
    });
    const error = messages.find((m) => m.type === "error")?.error?.message;
    const answer = messages
      .filter((m) => m.type === "text")
      .map((m) => m.part?.text || "")
      .join("");
    const ok =
      code === 0 &&
      !expired &&
      !error &&
      requests[0]?.stream === true &&
      requests[0].hasArgument === (mode !== "pipe-only") &&
      requests[0].hasPipeInput === piped &&
      (tool
        ? requests.length === 2 && requests[1].toolReturned && answer === "TOOL MATCH OK"
        : requests.length === 1 && answer === "LEXE MOCK OK");
    return {
      mode,
      exit: expired ? "timeout" : code,
      requests,
      answer,
      ok,
      ...(ok ? {} : { error: error || stderr.trim().slice(-400) }),
    };
  } finally {
    server.close();
    server.closeAllConnections();
    rmSync(root, { recursive: true, force: true });
  }
}
const results = [];
for (const bin of binaries) {
  const rows = [];
  for (const mode of ["no-stdin", "pipe-with-argument", "pipe-only", "tty-read"]) {
    const r = await probe(bin, mode);
    if (!r.ok) process.exitCode = 1;
    rows.push(r);
    console.error(basename(bin), mode, r.ok ? "OK" : r.error || "failed");
  }
  results.push({ binary: basename(bin), rows });
}
console.log(JSON.stringify(results, null, 2));
