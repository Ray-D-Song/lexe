// Read raw observations, including those outranked by a prerequisite or a
// runner status. These are leads for reproduction, never proof of corruption.
import { parseArgs } from "node:util";
import { classify, area } from "../classify.mjs";
import { jobDiagnostic, nativeDiagnostic } from "../process.mjs";
import { loadResults, tally } from "../results.mjs";
import { upstream } from "./scope.mjs";

const required = new Set(upstream);
const data =
  /^(?:crypto|webcrypto|buffer|text|encoding|zlib|stream|web|net|tls|http2?|https|fs|dgram|child_process|worker)$/;
const byteAssertion =
  /(?:\bBuffer\(|(?:Uint|Int)8Array\(|<Buffer |^[-+]\s+['"]?[a-f0-9]{16,}|(?:bytes?(?:Read|Written|Length)?|body|chunk|digest|signature|plaintext|ciphertext|payload|data\.length)\b[^\n]{0,120}(?:!==|===|\.equals\(|[Ee]qual\())/im;
const rejected =
  /Missing expected (?:exception|rejection)|must not be called|mustNotCall|unexpected (?:success|call)/i;

export function signals(r) {
  const x = r.lexe;
  const log = [x?.native, x?.fault, x?.stderr, x?.stdout].filter(Boolean).join("\n");
  const found = [];
  if (x?.native || nativeDiagnostic(log)) found.push("native-diagnostic");
  if (x?.jobError || jobDiagnostic(log)) found.push("job-error");
  if (x?.signal && !(x.timeout && x.signal === "SIGKILL")) found.push("signal");
  if (x?.timeout || r.status === "timeout") found.push("deadline");
  if (r.variable) found.push("variable");
  if (r.status === "pass") return found;
  if (required.has(r.id) || r.kind === "safety") found.push("required");
  if (!x && !r.observed && !r.diff) return found;
  const module = area(r);
  const name = r.id.split("/").at(-1);
  if (
    module === "fs" &&
    /(?:write|read|append|mkdir|mkdtemp|open|truncate|rename|copy|unlink|rmdir|link|chmod|chown|realpath|utimes|[-.]cp[-.]|[-.]rm[-.])/.test(
      name
    )
  )
    found.push("file-operation");
  if (data.test(module) && byteAssertion.test(log)) found.push("byte-assertion");
  if (
    data.test(module) &&
    /\b(?:6553[567]|13107[123]|26214[345]|[0-9]{5,})\s*!==|!==\s*[0-9]{5,}\b/.test(log)
  )
    found.push("length");
  if (/^(?:tls|https|http2|vm|worker|crypto|fs|events)$/.test(module) && rejected.test(log))
    found.push("unexpected-success");
  if (
    /(?:certificate|trust.chain|checkserveridentity|hostname.verification|timeout.escape|track.unmanaged|afterevaluate|abortsignal|transfer.list|structured.clone)/i.test(
      r.id
    )
  )
    found.push("boundary");
  if (
    r.diff &&
    r.kind !== "surface" &&
    r.diff.some(({ key }) =>
      /(?:\.exit|bytes|contents|cursor|stored|payload|body|authorized|reason|checksum|digest)/i.test(key)
    )
  )
    found.push("effect");
  return found;
}

export function review(runs) {
  const rows = [];
  for (const r of runs.values()) {
    const flags = signals(r);
    if (!flags.length) continue;
    const { priority, group } = classify(r);
    rows.push({ id: r.id, lane: r.kind, status: r.status, priority, group, flags });
  }
  return rows;
}

if (import.meta.main) {
  const { values, positionals: files } = parseArgs({
    options: { full: { type: "boolean" } },
    allowPositionals: true,
  });
  const { runs } = await loadResults({ files, full: values.full });
  const rows = review(runs);
  for (const row of rows) console.log(JSON.stringify(row));
  console.error(
    JSON.stringify({
      scanned: runs.size,
      flagged: rows.length,
      bySignal: tally(rows.flatMap((r) => r.flags)),
    })
  );
}
