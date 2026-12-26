// Additive safety contracts for e5a8ef97. Keep the six discovery inventories intact.
import { readFileSync } from "node:fs";

export const upstream = readFileSync(new URL("upstream.txt", import.meta.url), "utf8").trim().split("\n");
export const cases = [];
function matrix(boundary, group, ...axes) {
  let paths = [group];
  for (const axis of axes) paths = paths.flatMap((p) => axis.map((value) => p + "/" + value));
  for (const id of paths) cases.push({ boundary, group, id });
}

const styles = ["object", "array", "proxy", "nested"];
const apis = ["sync", "callback", "promise"];
matrix("files", "fs.options", ["read"], ["sync", "callback", "handle"], styles);
matrix("files", "fs.options", ["rm", "rmdir"], apis, styles);
matrix("files", "fs.write", ["write", "writev"], ["full", "short", "again", "stalled", "error"]);
matrix("files", "fs.write", ["handle"], ["full", "short"]);

const encodings = ["bytes", "utf8", "latin1", "binary", "hex", "base64"];
const writes = ["write", "end"];
matrix("transport", "net.bytes", writes, encodings);
matrix("transport", "http.pipe", ["end", "readable", "legacy", "empty"]);
matrix("transport", "http.options", ["object", "url", "legacy", "spread", "auth"]);
const sizes = [65535, 65536, 65537, 131073];
matrix("transport", "h2.upload", ["early", "late"], [...sizes, 139837]);
matrix("transport", "h2.download", ["plain", "tls"], ["end", "close"], [...sizes, 200000]);
matrix("transport", "h2.bytes", ["upload", "download"], writes, encodings);
matrix("process", "worker.init", [32, 48, 128]);
matrix("process", "worker.fds", ["default", "true", "false"], ["sync", "callback"]);
matrix("isolation", "vm.budget", ["new", "context"], ["success", "timeout", "microtask"]);
matrix("isolation", "tls.trust", ["none", "root", "intermediate", "both", "wrong-host"], ["default", "false", "true"]);
matrix("data", "crypto.update", ["hash", "hmac"], encodings);
matrix("data", "crypto.rsa", ["bytes", "hex", "base64"]);
matrix("data", "crypto.snapshot", ["digest", "sign", "verify", "signature"], ["stable", "reuse", "subview"]);
