import { spawn } from "node:child_process";
import http from "node:http";
import net from "node:net";
import { join } from "node:path";

const TIMEOUT = 20_000;

function runUnderLowNofile(fixtureName: string, limit: number) {
  const fixturePath = join(process.cwd(), "tests/unit", fixtureName);
  return spawn("sh", ["-c", `ulimit -n ${limit} && exec "$1" "$2"`, "_", process.argv[0], fixturePath]);
}

describe("HTTP accept() EMFILE survival and fd lifecycle", () => {
  it("releases socket fds across 160 retained requests under ulimit -n 64", async () => {
    if (process.platform === "win32") return;

    const child = runUnderLowNofile("http_retained_fd_check.fixture.mjs", 64);
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (d) => (stdout += d.toString()));
    child.stderr.on("data", (d) => (stderr += d.toString()));

    const code = await new Promise<number>((resolve, reject) => {
      const timer = setTimeout(() => {
        child.kill("SIGKILL");
        reject(new Error(`Timed out: stdout=${stdout} stderr=${stderr}`));
      }, TIMEOUT - 2_000);
      child.on("close", (c) => {
        clearTimeout(timer);
        resolve(c ?? -1);
      });
      child.on("error", (e) => {
        clearTimeout(timer);
        reject(e);
      });
    });

    expect(stderr).toBe("");
    expect(stdout).toContain("RETAINED_OK=160");
    expect(code).toBe(0);
  }, TIMEOUT);

  it("survives descriptor exhaustion (EMFILE) in accept() and recovers", async () => {
    if (process.platform === "win32") return;

    const child = runUnderLowNofile("http_emfile_survival.fixture.mjs", 64);
    let stdout = "";
    let stderr = "";
    let exitedEarly: number | null = null;
    child.stderr.on("data", (d) => (stderr += d.toString()));
    child.on("close", (c) => {
      exitedEarly = c ?? -1;
    });

    const port = await new Promise<number>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`No PORT printed: ${stderr}`)), 5_000);
      child.stdout.on("data", (d) => {
        stdout += d.toString();
        const match = stdout.match(/PORT=(\d+)/);
        if (match) {
          clearTimeout(timer);
          resolve(Number(match[1]));
        }
      });
    });

    const floodSockets: net.Socket[] = [];
    try {
      // Saturate the child's 64-fd limit to force accept() into EMFILE (os error 24).
      for (let i = 0; i < 80; i += 1) {
        const s = net.connect(port, "127.0.0.1");
        s.on("error", () => {});
        floodSockets.push(s);
      }

      await new Promise((r) => setTimeout(r, 250));
      expect(exitedEarly).toBeNull();
    } finally {
      for (const s of floodSockets) {
        try {
          s.destroy();
        } catch {}
      }
    }

    // Wait past backoff and verify the same server still serves requests.
    await new Promise((r) => setTimeout(r, 200));
    expect(exitedEarly).toBeNull();

    const body = await new Promise<string>((resolve, reject) => {
      const req = http.get(`http://127.0.0.1:${port}/`, (res) => {
        const chunks: Buffer[] = [];
        res.on("data", (c: Buffer) => chunks.push(c));
        res.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
      });
      req.on("error", reject);
    });
    expect(body).toBe("ok");

    await new Promise<void>((resolve) => {
      const req = http.get(`http://127.0.0.1:${port}/quit`, () => resolve());
      req.on("error", () => resolve());
    });
    child.kill("SIGTERM");
  }, TIMEOUT);
});
