import defaultImport from "node:tty";
import legacyImport from "tty";
import fs from "node:fs";
import { Socket } from "node:net";
import { Writable } from "node:stream";
import os from "node:os";
import path from "node:path";

it("node:tty should be the same as tty", () => {
  expect(defaultImport).toStrictEqual(legacyImport);
  for (const fd of [-1, 1.01, "1", 1n, null, undefined, Symbol("fd"), 0x80000000]) {
    expect(legacyImport.isatty(fd as number)).toBe(false);
  }
  expect(() => new defaultImport.ReadStream(-1)).toThrow(/positive integer/);
});

it("checks the supplied color environment independently of the descriptor", () => {
  const { getColorDepth, hasColors } = defaultImport.WriteStream.prototype;
  expect(getColorDepth({ FORCE_COLOR: "2" })).toBe(8);
  expect(getColorDepth({ NO_COLOR: "", TERM: "xterm-256color" })).toBe(1);
  expect(hasColors(256, { FORCE_COLOR: "2" })).toBe(true);
  expect(hasColors(257, { FORCE_COLOR: "2" })).toBe(false);
  expect(() => hasColors(1)).toThrow(RangeError);
  expect(() => hasColors(2.5)).toThrow(RangeError);
  expect(() => hasColors("1" as any)).toThrow(TypeError);
  if (process.platform !== "win32") {
    expect(hasColors({})).toBe(false);
    expect(getColorDepth({ TERM: "xterm-256color" })).toBe(8);
    expect(getColorDepth({ COLORTERM: "truecolor" })).toBe(24);
    expect(getColorDepth({ CI: "true", GITHUB_ACTIONS: "true" })).toBe(24);
  }
});

it("uses Socket streams for terminal reads and writes without reparenting redirected stdio", async () => {
  for (const stream of [defaultImport.ReadStream, defaultImport.WriteStream]) {
    expect(Object.getPrototypeOf(stream)).toBe(Socket);
    expect(Object.getPrototypeOf(stream.prototype)).toBe(Socket.prototype);
  }
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-tty-stream-"));
  const file = path.join(dir, "stdio.txt");
  const fd = fs.openSync(file, "w");
  try {
    const stream = new defaultImport.WriteStream(fd);
    expect(stream instanceof Socket).toBe(true);
    expect(process.stdout instanceof Writable).toBe(true);
    expect(stream.getWindowSize()).toEqual([stream.columns, stream.rows]);
    stream.cork();
    stream.write("e4bda0", "hex");
    stream.write(Buffer.from("好"));
    expect(fs.statSync(file).size).toBe(0);
    stream.uncork();
    await new Promise<void>((resolve) => stream.end(resolve));
    expect(stream.bytesWritten).toBe(6);
    expect(stream.writableFinished).toBe(true);
    expect(fs.readFileSync(file, "utf8")).toBe("你好");
  } finally {
    fs.closeSync(fd);
  }
  const input = fs.openSync(file, "r");
  try {
    const stream = new defaultImport.ReadStream(input, { writable: false });
    expect(stream instanceof Socket).toBe(true);
    stream.setEncoding("utf8");
    let text = "";
    await new Promise<void>((resolve, reject) => {
      stream.on("data", chunk => text += chunk);
      stream.once("end", resolve);
      stream.once("error", reject);
    });
    expect(text).toBe("你好");
    expect(stream.bytesRead).toBe(6);
  } finally {
    fs.closeSync(input);
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

it("WriteStream writes cleanly to non-stdio file descriptors", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-tty-fd-"));
  const filePath = path.join(dir, "out.txt");
  const fd = fs.openSync(filePath, "w");
  try {
    const ws = new defaultImport.WriteStream(fd);
    expect(ws.isTTY).toBe(false);
    await new Promise<void>((resolve) => {
      ws.write("hello non-stdio tty\n", () => resolve());
    });
    ws.end();
    expect(fs.readFileSync(filePath, "utf8")).toBe("hello non-stdio tty\n");
  } finally {
    fs.closeSync(fd);
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

it("handles SIGWINCH signal delivery via process.kill without terminating", () => {
  if (process.platform === "win32") return;
  let sawSignal = false;
  const onSig = (sig: string) => {
    if (sig === "SIGWINCH") sawSignal = true;
  };
  process.on("signal", onSig);
  expect(() => process.kill(process.pid, "SIGWINCH")).not.toThrow();
  process.off("signal", onSig);
  expect(sawSignal).toBe(false); // async delivery; verifying no crash/exit
});

it("WriteStream.end handles callback overload without stringifying callback function", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lexe-tty-end-"));
  const filePath = path.join(dir, "end.txt");
  const fd = fs.openSync(filePath, "w");
  try {
    const ws = new defaultImport.WriteStream(fd);
    expect(ws.write("first\n", "utf8", undefined as any)).toBe(true);
    let finishEvents = 0;
    ws.on("finish", () => {
      finishEvents++;
    });
    await new Promise<void>((resolve) => {
      ws.end(() => resolve());
    });
    expect(finishEvents).toBe(1);
    expect(fs.readFileSync(filePath, "utf8")).toBe("first\n");

    const filePath2 = path.join(dir, "end2.txt");
    const fd2 = fs.openSync(filePath2, "w");
    try {
      const ws2 = new defaultImport.WriteStream(fd2);
      await new Promise<void>((resolve) => {
        ws2.end(undefined as any, () => resolve());
      });
      expect(fs.readFileSync(filePath2, "utf8")).toBe("");
    } finally {
      fs.closeSync(fd2);
    }
  } finally {
    fs.closeSync(fd);
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
