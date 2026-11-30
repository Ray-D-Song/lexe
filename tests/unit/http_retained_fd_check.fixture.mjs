import assert from "node:assert/strict";
import http from "node:http";

const retained = [];

for (const insecureHTTPParser of [false, true]) {
  const server = http.createServer({ insecureHTTPParser }, (req, res) => {
    // Deliberately retain req/res/socket across all requests so GC cannot collect them.
    retained.push({ req, res, socket: req.socket });
    res.writeHead(200, { connection: "close" });
    res.end("ok");
  });

  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address();

  for (let i = 0; i < 80; i += 1) {
    const body = await new Promise((resolve, reject) => {
      const req = http.request(
        { host: "127.0.0.1", port, path: `/${i}`, headers: { connection: "close" } },
        (res) => {
          const chunks = [];
          res.on("data", (c) => chunks.push(c));
          res.on("end", () => resolve(Buffer.concat(chunks).toString("utf8")));
        }
      );
      req.on("error", reject);
      req.end();
    });
    assert.equal(body, "ok");
  }

  await new Promise((resolve) => server.close(resolve));
}

assert.equal(retained.length, 160);
console.log(`RETAINED_OK=${retained.length}`);
process.exit(0);
