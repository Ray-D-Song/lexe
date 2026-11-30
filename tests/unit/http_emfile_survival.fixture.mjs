import http from "node:http";

const server = http.createServer((req, res) => {
  if (req.url === "/quit") {
    res.writeHead(200, { connection: "close" });
    res.end("bye", () => server.close(() => process.exit(0)));
    return;
  }
  res.writeHead(200, { connection: "close" });
  res.end("ok");
});

server.listen(0, "127.0.0.1", () => {
  const addr = server.address();
  console.log(`PORT=${addr.port}`);
});
