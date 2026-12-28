import defaultImport from "node:child_process";
import assert from "node:assert/strict";
import legacyImport from "child_process";

import { openSync, closeSync, readFileSync, rmSync } from "node:fs";
import { EventEmitter } from "node:events";
import { PassThrough } from "node:stream";
import { join } from "node:path";
import { platform, tmpdir } from "node:os";
import process from "node:process";
import { getSystemErrorName, promisify } from "node:util";
const IS_WINDOWS = platform() === "win32";

it("node:child_process should be the same as child_process", () => {
  expect(defaultImport).toStrictEqual(legacyImport);
});

const { spawn, spawnSync, exec, execFile, execSync, execFileSync, fork, ChildProcess } =
  defaultImport;

describe("spawn", () => {
  it("inherits the current JS environment, including deletions, for sync and async children", () => {
    const script = `
      const { spawn, spawnSync } = require("node:child_process");
      delete process.env.LEXE_ENV_DELETED;
      process.env.LEXE_ENV_ADDED = "now";
      const args = ["-e", 'console.log(process.env.LEXE_ENV_ADDED, "LEXE_ENV_DELETED" in process.env)'];
      process.stdout.write(spawnSync(process.execPath, args).stdout);
      const child = spawn(process.execPath, args);
      child.stdout.on("data", data => process.stdout.write(data));
    `;
    const result = spawnSync(process.execPath, ["-e", script], {
      env: { ...process.env, LEXE_ENV_DELETED: "before" }, encoding: "utf8", timeout: 10000,
    });
    expect(result.status).toBe(0);
    expect(result.stdout.trim().split(/\r?\n/)).toEqual(["now false", "now false"]);
  });

  it("should spawn a child process", (done) => {
    // Use cross-platform commands
    const command = IS_WINDOWS ? "cmd" : "ls";
    const args = IS_WINDOWS ? ["/c", "dir"] : ["-l"];
    const child = spawn(command, args);
    child.on("exit", (code) => {
      try {
        expect(code).toEqual(0);
        // A descendant can inherit the read end of this pipe. An exit
        // listener must already see the parent writer as destroyed.
        expect(child.stdin.destroyed).toBe(true);
        done();
      } catch (error) {
        done(error);
      }
    });
  });
  it("should spawn in a diffrent directory", (done) => {
    // Use cross-platform commands for getting current directory
    const child = IS_WINDOWS
      ? spawn("cmd", ["/c", "cd"], { cwd: "./tests" })
      : spawn("pwd", { cwd: "./tests" });
    let output = "";
    child.stdout.on("data", (data) => {
      output += data.toString();
    });

    child.on("close", (code) => {
      try {
        // Split by either / or \ for cross-platform compatibility
        const dir = output.trim().split(/[/\\]/).at(-1);
        expect(dir).toEqual("tests");
        expect(code).toEqual(0);
        done();
      } catch (error) {
        done(error);
      }
    });
  });
  it("should capture output from the child process", (done) => {
    const command = "echo";
    const args = ["Hello, World!"];
    const child = spawn(command, args);
    let output = "";
    child.stdout.on("data", (data) => {
      output += data.toString();
    });

    child.on("close", (code) => {
      try {
        expect(output.trim()).toEqual(args[0]);
        expect(code).toEqual(0);
        done();
      } catch (error) {
        done(error);
      }
    });
  });

  it("should send input to the child process", (done) => {
    // Use cross-platform approach: Windows uses 'findstr .*' to echo all input, Unix uses 'cat'
    const command = IS_WINDOWS ? "findstr" : "cat";
    const args = IS_WINDOWS ? [".*"] : [];
    const input = "Hello, world!";
    const child = spawn(command, args);

    child.stdin.write(input);
    child.stdin.end();

    let output = "";
    child.stdout.on("data", (data) => {
      output += data.toString();
    });

    child.on("close", (code) => {
      try {
        expect(code).toEqual(0);
        expect(output.trim()).toEqual(input);
        done();
      } catch (error) {
        done(error);
      }
    });
  });

  it("reports ENOENT then close without an exit event", async () => {
    if (process.env._VIRTUAL_ENV) {
      //QEMU spawns nonexistent-command successfully
      return;
    }
    const command = join(tmpdir(), `lexe-missing-${process.pid}`);
    const child = spawn(command, ["arg"]);
    const events: string[] = [];
    let error: any;
    child.on("error", (err) => {
      events.push("error");
      error = err;
    });
    child.on("exit", () => events.push("exit"));
    const closed = await new Promise((resolve) => {
      child.on("close", (code, signal) => {
        events.push("close");
        resolve([code, signal]);
      });
    });
    expect(events).toEqual(["error", "close"]);
    expect(error.code).toBe("ENOENT");
    expect(error.path).toBe(command);
    expect(error.spawnargs).toEqual(["arg"]);
    expect(closed).toEqual([error.errno, null]);
    expect(child.exitCode).toBe(error.errno);
  });

  it("should handle child process termination", (done) => {
    // Use cross-platform long-running command: Windows uses 'ping -n 999 localhost', Unix uses 'sleep 999'
    const child = IS_WINDOWS
      ? spawn("ping", ["-n", "999", "localhost"])
      : spawn("sleep", ["999"]);

    child.on("exit", (code, signal) => {
      try {
        if (IS_WINDOWS) {
          // lexe on Windows returns exit code 1 when killed
          expect(code).toEqual(1);
        } else {
          expect(code).toBeNull();
        }
        expect(signal).toEqual("SIGKILL");
        done();
      } catch (error) {
        done(error);
      }
    });

    setTimeout(() => {
      child.kill("SIGKILL"); //SIGINT does not forward to children on Linux
    }, 50);
  });

  it("should handle child process stdio inherit", (done) => {
    const child = spawn("echo", ["123"], { stdio: "inherit" });
    child.on("exit", (code) => {
      try {
        expect(code).toEqual(0);
        done();
      } catch (error) {
        done(error);
      }
    });
  });
  it("should handle child process stdio ignore", (done) => {
    const child = spawn("echo", ["123"], { stdio: "ignore" });
    child.on("exit", (code) => {
      try {
        expect(code).toEqual(0);
        done();
      } catch (error) {
        done(error);
      }
    });
  });

  it("should have a process exitCode", async () => {
    const testExitCode = async (
      exitCodeValue: number | string,
      expectedCode: number
    ) => {
      const proc = spawn(process.argv0, [
        "-e",
        `process.exitCode = ${exitCodeValue}`,
      ]);
      await new Promise<void>((resolve) => {
        proc.on("exit", (code) => {
          expect(code).toEqual(expectedCode);
          resolve();
        });
      });
    };

    await testExitCode(241212341, 181);
    await testExitCode(-1, 255);
    await testExitCode(1, 1);
    await testExitCode(-1231231231, 1);
    await testExitCode(266, 10);
    await testExitCode("266", 10);
  });

  // Skip on Windows - detached process behavior differs significantly
  (IS_WINDOWS ? it.skip : it)(
    "should handle detached child process termination",
    (done) => {
      const sleepCmd = "spawn('sleep', ['999']";

      const parentProc = spawn(process.argv0, [
        "-e",
        `
        import {spawn} from "child_process";
        const child = ${sleepCmd}, {
          detached: true,
          stdio: 'ignore'
        });
        console.log(child.pid.toString());
      `,
      ]);

      let detachedPidString = "";
      parentProc.stdout.on("data", (data) => {
        detachedPidString += data.toString();
        // Kill parent once we have the PID - parent would otherwise wait for detached child
        parentProc.kill();
      });

      parentProc.on("error", (err) => {
        done(err);
      });

      parentProc.on("close", () => {
        try {
          const detachedPid = parseInt(detachedPidString.trim());
          expect(detachedPid).toBeGreaterThan(0);
          // Verify detached process survived parent termination
          const exists = process.kill(detachedPid, 0);
          expect(exists).toBe(true);
          // Clean up the detached process
          process.kill(detachedPid, "SIGKILL");
          done();
        } catch (error) {
          done(error);
        }
      });
    }
  );
});

describe("fork (unix IPC)", () => {
  it("exchanges clone_wire messages over fork IPC", async () => {
    if (IS_WINDOWS) {
      return;
    }
    const childPath = join(process.cwd(), "tests/unit/child_process_fork.fixture.mjs");
    const child = fork(childPath, [], { serialization: "advanced" });
    expect(child instanceof ChildProcess).toBe(true);
    expect(child.connected).toBe(true);
    assert.throws(() => (child as any).send(), { code: "ERR_MISSING_ARGS" });
    for (const value of [123n, Symbol("x"), () => {}]) {
      assert.throws(() => (child as any).send(value), { code: "ERR_INVALID_ARG_TYPE" });
    }
    const reply = new Promise<unknown>((resolve) => {
      child.once("message", resolve);
    });
    child.send({ ping: 1 });
    expect(await reply).toEqual({ pong: 1 });
    child.kill();
    await new Promise<void>((resolve) => child.once("exit", () => resolve()));
  });

  it("supports serialization: 'json' and disconnect()", async () => {
    if (IS_WINDOWS) {
      return;
    }
    const childPath = join(process.cwd(), "tests/unit/child_process_fork.fixture.mjs");
    const child = fork(childPath, [], { serialization: "json" });
    expect(child.connected).toBe(true);
    expect((child as any)._channel).toBe(child.channel);
    expect(Object.keys(child).includes("_channel")).toBe(false);
    assert.throws(() => (child as any).send(undefined), { code: "ERR_MISSING_ARGS" });
    assert.throws(() => (child as any).send(Symbol()), {
      code: "ERR_INVALID_ARG_TYPE",
      message: /one of type string, object, number, or boolean.*symbol/,
    });
    const reply = new Promise<unknown>((resolve) => {
      child.once("message", resolve);
    });
    child.send({ ping: 42 });
    expect(await reply).toEqual({ pong: 42 });

    const disconnected = new Promise<void>((resolve) => {
      child.once("disconnect", () => resolve());
    });
    child.disconnect();
    await disconnected;
    expect(child.connected).toBe(false);
    expect((child as any)._channel).toBe(null);

    child.kill();
    await new Promise<void>((resolve) => child.once("exit", () => resolve()));
  });
});

describe("spawnSync, execSync, and execFileSync", () => {
  it("encodes string input once and only sends the visible bytes of views", () => {
    const echo = ["-e", 'process.stdout.write(require("node:fs").readFileSync(0))'];
    const raw = Buffer.from([0x41, 0, 0xff, 0x80]);
    for (const encoding of ["hex", "base64", "latin1", "utf16le"] as const) {
      const input = raw.toString(encoding);
      const result = spawnSync(process.execPath, echo, { encoding, input });
      expect(result.status).toBe(0);
      expect(result.stdout).toBe(input);
    }
    const input = new DataView(raw.buffer, raw.byteOffset + 1, 2);
    expect(execFileSync(process.execPath, echo, { encoding: "hex", input })).toBe("00ff");
    expect(() => spawnSync(process.execPath, echo, { input: [65] as any })).toThrow();
  });

  it("spawnSync captures Buffer output, status, and output array", () => {
    const res = spawnSync("echo", ["hello-sync"]);
    expect(res.pid).toBeGreaterThan(0);
    expect(res.status).toBe(0);
    expect(res.signal).toBeNull();
    expect(Buffer.isBuffer(res.stdout)).toBe(true);
    expect(Buffer.isBuffer(res.stderr)).toBe(true);
    expect(res.output[0]).toBeNull();
    expect(res.stdout.toString().trim()).toBe("hello-sync");
  });

  it("spawnSync supports input, encoding, and shell", () => {
    const cmd = IS_WINDOWS ? "findstr .*" : "cat";
    const res = spawnSync(cmd, [], {
      input: "sync-input-line\n",
      encoding: "utf8",
      shell: true,
    });
    expect(res.status).toBe(0);
    expect(typeof res.stdout).toBe("string");
    expect(res.stdout.trim()).toBe("sync-input-line");
  });

  it("spawnSync returns error object without throwing on ENOENT", () => {
    const res = spawnSync("definitely-nonexistent-binary-lexe-xyz");
    expect(res.pid).toBe(0);
    expect(res.output).toBeNull();
    expect(res.status).toBeNull();
    expect(res.error).toBeDefined();
    expect(res.error.code).toBe("ENOENT");
  });

  it("spawnSync enforces timeout and maxBuffer", () => {
    if (!IS_WINDOWS) {
      const timed = spawnSync("sleep", ["5"], { timeout: 30, killSignal: "SIGKILL" });
      expect(timed.error?.code).toBe("ETIMEDOUT");
      expect(timed.signal).toBe("SIGKILL");

      const capped = spawnSync("sh", ["-c", "head -c 4096 /dev/zero | tr '\\0' 'a'"], {
        maxBuffer: 128,
      });
      expect(capped.error?.code).toBe("ENOBUFS");
      expect(getSystemErrorName((capped.error as any).errno)).toBe("ENOBUFS");
      expect(capped.stdout.length).toBeGreaterThan(128);
      expect(capped.output[1]).toEqual(capped.stdout);
    }
  });

  it("execSync and execFileSync return Buffer or decoded string and throw with metadata on failure", () => {
    const buf = execSync("echo exec-sync-buf");
    expect(Buffer.isBuffer(buf)).toBe(true);
    expect(buf.toString().trim()).toBe("exec-sync-buf");

    const str = execFileSync("echo", ["exec-file-sync"], { encoding: "utf8" });
    expect(typeof str).toBe("string");
    expect(str.trim()).toBe("exec-file-sync");

    if (!IS_WINDOWS) {
      let caught: any;
      try {
        execSync("echo out-msg; echo err-msg >&2; exit 7", { encoding: "utf8" });
      } catch (err) {
        caught = err;
      }
      expect(caught).toBeDefined();
      expect(caught.status).toBe(7);
      expect(caught.pid).toBeGreaterThan(0);
      expect(String(caught.stdout)).toContain("out-msg");
      expect(String(caught.stderr)).toContain("err-msg");
    }
  });
});

describe("spawn options, properties, stdio, and unref", () => {
  it("exposes spawnfile, spawnargs, spawn event, exitCode, signalCode, and killed", async () => {
    const child = spawn("echo", ["props"]);
    expect(child).toBeInstanceOf(EventEmitter);
    expect(child.on).toBe(EventEmitter.prototype.on);
    expect(Object.hasOwn(child, "spawnfile")).toBe(true);
    expect(Object.hasOwn(child, "connected")).toBe(true);
    expect(child.spawnargs).toBe(child.spawnargs);
    expect(typeof child.send).toBe("undefined");
    expect(typeof child.disconnect).toBe("undefined");
    expect(child.spawnfile).toBe("echo");
    expect(child.spawnargs).toEqual(["echo", "props"]);
    expect(child.exitCode).toBeNull();
    expect(child.signalCode).toBeNull();
    expect(child.killed).toBe(false);
    expect(child.connected).toBe(false);

    const events: string[] = [];
    child.on("spawn", () => events.push("spawn"));
    child.stdout.on("data", () => events.push("data"));
    child.stdout.on("end", () => events.push("stdout end"));
    child.stderr.on("end", () => events.push("stderr end"));
    child.on("exit", () => events.push("exit"));
    const code = await new Promise<number | null>((resolve) => {
      child.once("close", (c) => resolve(c));
    });
    expect(events[0]).toBe("spawn");
    expect(events.filter((event) => event === "spawn")).toHaveLength(1);
    expect(events).toContain("data");
    expect(code).toBe(0);
    expect(child.exitCode).toBe(0);
    expect(child.signalCode).toBeNull();
  });

  it("validates serialization option and handles pre-aborted / mid-flight AbortSignal", async () => {
    expect(() => spawn("echo", ["ok"], { serialization: "bogus" as any })).toThrow();

    const preAc = new AbortController();
    preAc.abort();
    const preChild = spawn("sleep", ["5"], { signal: preAc.signal });
    const preErr = await new Promise<any>((resolve) => {
      preChild.once("error", resolve);
    });
    expect(preErr.name).toBe("AbortError");
    expect(preErr.code).toBe("ABORT_ERR");

    if (!IS_WINDOWS) {
      const ac = new AbortController();
      const child = spawn("sleep", ["10"], { signal: ac.signal });
      const errPromise = new Promise<any>((resolve) => child.once("error", resolve));
      setTimeout(() => ac.abort(), 30);
      const err = await errPromise;
      expect(err.name).toBe("AbortError");
      expect(err.code).toBe("ABORT_ERR");
    }
  });

  it("keeps shared stdout and stderr open after a child pipe reaches EOF", () => {
    const parent = spawnSync(process.execPath, ["-e", `
      const { spawn } = require("node:child_process");
      const first = spawn(process.execPath, ["-e", "process.stdout.write('one')"]);
      const second = spawn(process.execPath, ["-e",
        "process.stdin.once('data', c => process.stderr.write(c))"]);
      for (const dest of [process.stdout, process.stderr]) {
        dest.once("finish", () => { process.exitCode = 2; });
        first.stdout.pipe(dest);
        second.stderr.pipe(dest);
      }
      first.once("close", () => second.stdin.end("two"));
      second.once("close", () => process.stdout.write("!"));
    `], { timeout: 5000, encoding: "utf8" });
    expect(parent.status).toBe(0);
    expect(parent.stdout).toBe("onetwo!");
    expect(parent.stderr).toBe("onetwo");
  });

  it("resumes a signal timeout created between two referenced children", () => {
    // Isolate the parent from the test runner's referenced timers.
    const parent = spawnSync(process.execPath, ["-e", `
      const { spawn } = require("node:child_process");
      const run = (...args) => spawn(process.execPath, ...args);
      run(["-e", "0"]).once("close", () => {
        const signal = AbortSignal.timeout(50);
        const child = run(["-e", "setTimeout(()=>{}, 1000)"], { signal });
        let issue;
        child.once("error", error => { issue = error.code; });
        child.once("close", () => console.log(issue, signal.aborted));
      });
    `], { timeout: 5000, encoding: "utf8" });
    expect(parent.status).toBe(0);
    expect(parent.stdout.trim()).toBe("ABORT_ERR true");
  });

  it("supports timeout + killSignal, argv0, and overlapped stdio", async () => {
    if (!IS_WINDOWS) {
      const argv0Child = spawn("sh", ["-c", "echo $0"], { argv0: "custom-lexe-argv0" });
      let out = "";
      argv0Child.stdout.on("data", (d: Buffer) => {
        out += d.toString();
      });
      await new Promise<void>((resolve) => argv0Child.once("close", () => resolve()));
      expect(out.trim()).toBe("custom-lexe-argv0");

      const timedChild = spawn("sleep", ["10"], { timeout: 40, killSignal: "SIGKILL" });
      const [, sig] = await new Promise<[any, any]>((resolve) => {
        timedChild.once("close", (c, s) => resolve([c, s]));
      });
      expect(sig).toBe("SIGKILL");
      expect(timedChild.signalCode).toBe("SIGKILL");
    }

    const overlapped = spawn("echo", ["ov"], { stdio: ["overlapped", "pipe", "ignore"] });
    expect(overlapped.stderr).toBeNull();
    let ovOut = "";
    overlapped.stdout.on("data", (d: Buffer) => {
      ovOut += d.toString();
    });
    await new Promise<void>((resolve) => overlapped.once("close", () => resolve()));
    expect(ovOut.trim()).toBe("ov");
  });

  it("supports numeric fd without closing parent fd and extra fd 3 pipe on Unix", async () => {
    if (IS_WINDOWS) {
      return;
    }
    const outFile = join(tmpdir(), `lexe-cp-fd-${process.pid}-${Date.now()}.txt`);
    const fd = openSync(outFile, "w+");
    try {
      const fdChild = spawn("echo", ["fd-write-ok"], { stdio: ["ignore", fd, "ignore"] });
      await new Promise<void>((resolve) => fdChild.once("close", () => resolve()));
    } finally {
      // Parent fd must remain valid after child exits.
      closeSync(fd);
    }
    expect(readFileSync(outFile, "utf8").trim()).toBe("fd-write-ok");
    rmSync(outFile, { force: true });

    const pipeChild = spawn("sh", ["-c", "read line <&3; echo got:$line >&3"], {
      stdio: ["ignore", "pipe", "pipe", "pipe"],
    });
    expect(pipeChild.stdio.length).toBe(4);
    const p3 = pipeChild.stdio[3];
    let p3Out = "";
    p3.on("data", (d: Buffer) => {
      p3Out += d.toString();
    });
    p3.write("ping3\n");
    await new Promise<void>((resolve) => pipeChild.once("close", () => resolve()));
    expect(p3Out.trim()).toBe("got:ping3");
  });

  it("unref() still emits exit/close when another timer keeps the loop alive", async () => {
    const child = spawn("echo", ["unref-still-fires"]);
    child.unref();
    const events: string[] = [];
    await new Promise<void>((resolve) => {
      const keepAlive = setTimeout(() => {}, 1000);
      child.once("exit", (code) => events.push(`exit:${code}`));
      child.once("close", (code) => {
        events.push(`close:${code}`);
        clearTimeout(keepAlive);
        resolve();
      });
    });
    expect(events).toEqual(["exit:0", "close:0"]);
  });

  it("promisified exec functions expose the child and both output streams", async () => {
    const run = promisify(execFile);
    const source = "process.stdout.write('out'); process.stderr.write('err')";
    const pending = run(process.execPath, ["-e", source]);
    expect(pending.child).toBeInstanceOf(ChildProcess);
    expect(await pending).toEqual({ stdout: "out", stderr: "err" });
    const error = await run(process.execPath, ["-e", source + "; process.exitCode = 7"])
      .catch((err) => err);
    expect([error.code, error.stdout, error.stderr]).toEqual([7, "out", "err"]);
    const shell = promisify(exec)("echo hello");
    expect(shell.child).toBeInstanceOf(ChildProcess);
    expect((await shell).stdout.trim()).toBe("hello");
  });

  it("exec and execFile support encoding, timeout, and maxBuffer", async () => {
    const buf = await new Promise<Buffer>((resolve, reject) => {
      exec("echo async-exec-buf", { encoding: "buffer" }, (err: any, stdout: any) => {
        if (err) reject(err);
        else resolve(stdout);
      });
    });
    expect(Buffer.isBuffer(buf)).toBe(true);
    expect(buf.toString().trim()).toBe("async-exec-buf");

    const fileStr = await new Promise<string>((resolve, reject) => {
      execFile("echo", ["async-exec-file"], { encoding: "utf8" }, (err: any, stdout: any) => {
        if (err) reject(err);
        else resolve(stdout);
      });
    });
    expect(fileStr.trim()).toBe("async-exec-file");

    const bytes = ["-e", "process.stdout.write(Buffer.from([65, 255, 0, 66]))"];
    for (const encoding of [undefined, "unsupported"]) {
      const out = await new Promise<Buffer>((resolve, reject) => {
        execFile(process.execPath, bytes, { encoding } as any, (err: any, stdout: any) => {
          if (err) reject(err);
          else resolve(stdout);
        });
      });
      expect(Buffer.isBuffer(out)).toBe(true);
      expect(out.toString("hex")).toBe("41ff0042");
    }
    const capped = await new Promise<any>((resolve) => {
      execFile(process.execPath, bytes, { maxBuffer: 2, encoding: "buffer" },
        (error, stdout) => resolve({ error, stdout }));
    });
    expect(capped.error?.code).toBe("ERR_CHILD_PROCESS_STDIO_MAXBUFFER");
    expect(capped.stdout.toString("hex")).toBe("41ff");
  });

  it("supports pipe, setEncoding, asyncIterator on stdout and write/end overloads on stdin", async () => {
    // pipe + stdin write("...", "utf8", cb) -> true + end("...", cb)
    const cmd = IS_WINDOWS ? "findstr" : "cat";
    const args = IS_WINDOWS ? [".*"] : [];
    const child = spawn(cmd, args);
    const pt = new PassThrough();
    child.stdout.pipe(pt);

    const ptChunks: Buffer[] = [];
    pt.on("data", (c: Buffer) => ptChunks.push(Buffer.from(c)));
    const echoed = IS_WINDOWS ? null : new Promise<void>((resolve) => pt.once("data", () => resolve()));
    const ptEnded = new Promise<void>((resolve) => pt.once("end", () => resolve()));

    const wrote = await new Promise<boolean>((resolve, reject) => {
      const ok = child.stdin.write("hello-", "utf8", (err?: any) => {
        if (err) reject(err);
        else resolve(ok);
      });
    });
    expect(wrote).toBe(true);
    // Interactive stdin must flush short writes even when end() is delayed.
    if (echoed) await echoed;

    await new Promise<void>((resolve) => {
      child.stdin.end("world\n", "utf8", () => resolve());
      expect(child.stdin.writableEnded).toBe(true);
      expect(child.stdin.writableFinished).toBe(false);
    });
    expect(child.stdin.writableFinished).toBe(true);
    await ptEnded;
    expect(Buffer.concat(ptChunks).toString("utf8").trim()).toBe("hello-world");

    // setEncoding + Symbol.asyncIterator
    const c2 = spawn("echo", ["iter-line"]);
    c2.stdout.setEncoding("utf8");
    let collected = "";
    for await (const chunk of c2.stdout as any) {
      expect(typeof chunk).toBe("string");
      collected += chunk;
    }
    expect(collected.trim()).toBe("iter-line");
    // Late subscribers must see the completed native pipe, even after close.
    await require("node:stream/promises").finished(c2.stdout);
  });
});

it("rejects invalid commands, env keys and abort signals before spawn", () => {
  for (const call of [
    () => spawn(""),
    () => spawnSync(process.execPath, ["ignored\0suffix"]),
    () => execFile(process.execPath, { env: { ["bad\0key"]: "1" } }),
  ]) {
    require("node:assert").throws(call, { code: "ERR_INVALID_ARG_VALUE", name: "TypeError" });
  }
  require("node:assert").throws(() => spawn(process.execPath, { timeout: -1 }), { code: "ERR_OUT_OF_RANGE" });
  expect(() => promisify(execFile)(process.execPath, { signal: {} as AbortSignal })).toThrow();
});

if (!IS_WINDOWS) {
  it("hands a child pipe to a second process and resumes JS reads after exit", async () => {
    const producer = spawn("cat");
    const consumer = spawn("head", ["-n", "1"], { stdio: [producer.stdout, "pipe", "inherit"] });
    const line = (stream: any) => new Promise<string>((resolve, reject) => {
      stream.once("error", reject);
      stream.once("data", (data: Buffer) => resolve(data.toString()));
    });
    try {
      const first = line(consumer.stdout);
      const exited = new Promise(resolve => consumer.once("exit", resolve));
      producer.stdin.write("first\n");
      expect(await first).toBe("first\n");
      expect(await exited).toBe(0);
      const second = line(producer.stdout);
      producer.stdin.end("second\n");
      expect(await second).toBe("second\n");
    } finally {
      if (producer.exitCode == null) producer.kill();
      if (consumer.exitCode == null) consumer.kill();
    }
  });

  it("delivers IPC messages over an inherited channel with an extra duplex pipe", async () => {
    const source = `
      const pipe = new (require("node:net").Socket)({ fd: 4 });
      pipe.unref();
      pipe.on("data", chunk => pipe.write(chunk));
      process.on("message", msg => process.send({ ...msg, missing: undefined }));
    `;
    const child = spawn(process.execPath, ["-e", source], {
      stdio: ["ignore", "ignore", "inherit", "ipc", "pipe"],
    });
    const pipe: any = child.stdio[4];
    const reply = new Promise(resolve => child.once("message", resolve));
    const echo = new Promise<string>(resolve => pipe.on("data", (data: Buffer) => resolve(data.toString())));
    const exit = new Promise(resolve => child.once("exit", resolve));
    try {
      pipe.write("pipe");
      child.send({ name: "ipc" });
      expect(await reply).toEqual({ name: "ipc" });
      expect(await echo).toBe("pipe");
      child.disconnect();
      expect(await exit).toBe(0);
    } finally {
      if (child.exitCode == null) child.kill();
    }
  });
}
