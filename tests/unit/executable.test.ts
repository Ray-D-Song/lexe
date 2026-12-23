import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { arch, platform, tmpdir } from "node:os";
import { join } from "node:path";
import { spawnCapture } from "./test-utils";

const TIMEOUT = 30000;
const IS_WINDOWS = platform() === "win32";

const currentLexePlatform = (): string => {
  const os = platform();
  const cpu = arch();
  if (os === "linux") return cpu === "arm64" ? "linux-arm64" : "linux-x64";
  if (os === "darwin") return cpu === "arm64" ? "darwin-arm64" : "darwin-x64";
  if (os === "win32") return cpu === "arm64" ? "windows-arm64" : "windows-x64";
  throw new Error(`Unsupported test platform: ${os}-${cpu}`);
};

const run = async (
  filename: string,
  args: string[] = []
): Promise<{ code: number; output: string }> => {
  const { code, stdout, stderr } = await spawnCapture(filename, args);
  return { code, output: stdout + stderr };
};

describe("executable compilation", () => {
  let tmpDir: string;

  const createTestScript = async (content: string): Promise<string> => {
    const scriptPath = join(tmpDir, "exe_test.js");
    await writeFile(scriptPath, content, "utf8");
    return scriptPath;
  };

  beforeEach(async () => {
    tmpDir = await mkdtemp(join(tmpdir(), "lexe-test-compile"));
  });

  afterEach(async () => {
    await rm(tmpDir, { force: true, recursive: true });
  });

  it(
    "runs the standalone entry with its own arguments, stdout and exit code",
    async () => {
      const entry = await createTestScript(`
        const args = process.argv.slice(1);
        console.log(JSON.stringify(args));
        if (args[0] === "exit") process.exit(42);
        if (args[0] === "1") process.exit(args[0]);
        process.exit(0);
      `);
      const exePath = join(tmpDir, "exe_test");
      const result = await spawnCapture(process.argv0, [
        "compile",
        entry,
        exePath,
        "--executable",
      ]);
      if (result.code !== 0) {
        throw new Error(`Compilation failed: ${result.stdout}${result.stderr}`);
      }

      // Run the same artifact for each invocation, including flags that the
      // runtime would normally consume before evaluating an entry point.
      const invocations: [string[], number][] = [
        [[], 0],
        [["exit"], 42],
        [["1"], 1],
        [["--version", "--help", "arg3"], 0],
      ];
      for (const [args, expectedCode] of invocations) {
        const { code, output } = await run(exePath, args);
        expect(output.trim()).toBe(JSON.stringify(args));
        expect(code).toBe(expectedCode);
      }
    },
    TIMEOUT
  );

  it(
    "should support explicit -p and -d flags for current platform",
    async () => {
      const targetPlatform = currentLexePlatform();
      const scriptPath = await createTestScript("console.log('platform-ok');");
      const {
        code: compileResult,
        stdout,
        stderr,
      } = await spawnCapture(process.argv0, [
        "compile",
        scriptPath,
        "--executable",
        "-o",
        "custom",
        "-d",
        tmpDir,
        "-p",
        targetPlatform,
      ]);
      if (compileResult !== 0) {
        throw new Error(
          `Compilation failed (${compileResult}): ${stdout}${stderr}`
        );
      }

      const outName = IS_WINDOWS
        ? `custom-${targetPlatform}.exe`
        : `custom-${targetPlatform}`;
      const packagedPath = join(tmpDir, outName);
      const { code: execResult, output } = await run(packagedPath);
      if (execResult !== 0 || output.trim() !== "platform-ok") {
        throw new Error(`Unexpected run result (${execResult}): ${output}`);
      }
    },
    TIMEOUT
  );

  it(
    "should fail cleanly on invalid platform",
    async () => {
      const scriptPath = await createTestScript("console.log('nope');");
      const { code, stdout, stderr } = await spawnCapture(process.argv0, [
        "compile",
        scriptPath,
        "--executable",
        "-p",
        "invalid-platform",
        "-d",
        tmpDir,
      ]);
      if (code === 0) {
        throw new Error("Expected non-zero exit code for invalid platform");
      }
      const combined = stdout + stderr;
      if (!combined.includes("Unknown platform")) {
        throw new Error(
          `Expected 'Unknown platform' in error, got: ${combined}`
        );
      }
    },
    TIMEOUT
  );
});
