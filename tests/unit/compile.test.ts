import fs from "node:fs/promises";
import { tmpdir, platform } from "node:os";
import { spawnCapture } from "./test-utils";

const IS_WINDOWS = platform() === "win32";

const compile = async (
  filename: string,
  outputFilename: string,
  executable = false
) => {
  const args = ["compile", filename, outputFilename];
  if (executable) {
    args.push("--executable");
  }
  const { code, stdout, stderr } = await spawnCapture(process.argv0, args);
  return { stdout, stderr, status: code, signal: undefined };
};

const run = async (filename: string) => {
  const { code, stdout, stderr } = await spawnCapture(process.argv0, [
    filename,
  ]);
  return { stdout, stderr, status: code };
};

const runExecutable = async (filename: string) => {
  const { code, stdout, stderr } = await spawnCapture(filename, []);
  return { stdout, stderr, status: code };
};

describe("lexe compile", async () => {
  const tmpDir = await fs.mkdtemp(`${tmpdir()}/lexe-test-compile`);

  it("can compile and run empty", async () => {
    const tmpOutput = `${tmpDir}/empty.lbt`;

    const compileResult = await compile("fixtures/empty.js", tmpOutput);

    expect(compileResult.stderr).toEqual("");
    expect(compileResult.signal).toEqual(undefined);

    const runResult = await run(tmpOutput);

    expect(runResult.stdout).toEqual("");
    expect(runResult.stderr).toEqual("");
    expect(runResult.status).toEqual(0);
  });

  it("can compile and run console.log", async () => {
    const tmpOutput = `${tmpDir}/console.log.lbt`;

    const compileResult = await compile("fixtures/hello.js", tmpOutput);

    expect(compileResult.stderr).toEqual("");
    expect(compileResult.signal).toEqual(undefined);

    const runResult = await run(tmpOutput);

    expect(runResult.stdout).toEqual("hello world!\n");
    expect(runResult.stderr).toEqual("");
    expect(runResult.status).toEqual(0);
  });

  it("preserves the uncaught primitive diagnostic and exit status in bytecode", async () => {
    const tmpOutput = `${tmpDir}/throws.lbt`;

    const compileResult = await compile("fixtures/throw.js", tmpOutput);

    expect(compileResult.stderr).toEqual("");
    expect(compileResult.signal).toEqual(undefined);

    const source = await run("fixtures/throw.js");
    const binary = await run(tmpOutput);
    const file = require("node:fs").realpathSync("fixtures/throw.js");
    const bin = require("node:path").basename(process.argv0).replace(/\.exe$/i, "");
    const diagnostic = "42\n(Use `" + bin + " --trace-uncaught ...` to show where the exception was thrown)\n\nNode.js " +
      process.version + "\n";
    expect(source).toEqual({
      stdout: "",
      stderr: "\n" + file + ":1\nthrow 42;\n^\n" + diagnostic,
      status: 1,
    });
    // Bytecode retains the module name and line, without embedding source
    // or reading a possibly unrelated file relative to the new cwd.
    expect(binary).toEqual({
      stdout: "",
      stderr: "fixtures/throw:1\n" + diagnostic,
      status: 1,
    });
  });

  it("can create a self-contained executable", async () => {
    // On Windows, executables need .exe extension
    const tmpExe = IS_WINDOWS
      ? `${tmpDir}/hello_exe.exe`
      : `${tmpDir}/hello_exe`;

    // Create a self-contained executable
    const compileResult = await compile("fixtures/hello.js", tmpExe, true);

    expect(compileResult.stderr).toEqual("");
    expect(compileResult.signal).toEqual(undefined);

    // Check that the file exists and is executable
    const stat = await fs.stat(tmpExe);
    expect(stat.isFile()).toBe(true);

    if (IS_WINDOWS) {
      // On Windows, verify the file has .exe extension (which makes it executable)
      expect(tmpExe.endsWith(".exe")).toBe(true);
    } else {
      // On Unix, verify executable bits are set (0o111 is uga+x)
      expect(!!(stat.mode & 0o111)).toBe(true);
    }

    // Verify the executable actually runs correctly on both platforms
    const runResult = await runExecutable(tmpExe);
    expect(runResult.stdout).toEqual("hello world!\n");
    expect(runResult.status).toEqual(0);
  }, 30000);

  afterAll(async () => {
    await fs.rmdir(tmpDir, { recursive: true });
  });
});

it("writes a standalone Lexe SEA payload and protects its input files", async () => {
  const dir = await fs.mkdtemp(`${tmpdir()}/lexe-sea-`);
  try {
    const main = `${dir}/entry.js`;
    const config = `${dir}/config.json`;
    const output = `${dir}/app.blob`;
    const asset = `${dir}/data.txt`;
    await fs.writeFile(main, 'console.log("hello")');
    await fs.writeFile(asset, "embedded sample");
    const generate = async (out: string) => {
      await fs.writeFile(config, JSON.stringify({ main, output: out, assets: { data: asset } }));
      return spawnCapture(process.execPath, ["--experimental-sea-config", config]);
    };
    const fromConfig = () => spawnCapture(process.execPath, ["--experimental-sea-config", config]);
    await fs.writeFile(config, '{"main"');
    expect((await fromConfig()).stderr).toContain("SyntaxError: Expected ':' after property name");
    await fs.writeFile(config, JSON.stringify({ main, output, useSnapshot: "no" }));
    expect((await fromConfig()).stderr).toContain('"useSnapshot" field');
    expect((await generate(dir)).stderr).toContain("Cannot write output to " + dir);
    expect((await generate(output)).code).toBe(0);
    const blob = await fs.readFile(output);
    expect(blob.subarray(0, 5).toString()).toBe("lsea1");
    expect(blob.includes(Buffer.from("embedded sample"))).toBe(true);
    expect((await generate(main)).code).not.toBe(0);
    expect(await fs.readFile(main, "utf8")).toBe('console.log("hello")');
  } finally {
    await fs.rm(dir, { recursive: true, force: true });
  }
});
