// RFC 3492 Bootstring with the Punycode parameters. This legacy module
// encodes labels verbatim, without URL parsing or Unicode normalization.
const base = 36;
const maxInt = 0x7fffffff;
const alphabet = "abcdefghijklmnopqrstuvwxyz0123456789";

function adapt(delta: number, count: number, first: boolean) {
  delta = Math.floor(delta / (first ? 700 : 2));
  delta += Math.floor(delta / count);
  let bias = 0;
  while (delta > 455) {
    delta = Math.floor(delta / 35);
    bias += base;
  }
  return bias + Math.floor((36 * delta) / (delta + 38));
}

function threshold(k: number, bias: number) {
  return Math.max(1, Math.min(k - bias, 26));
}

function overflow(): never {
  throw new RangeError("Overflow: input needs wider integers to process");
}

function ucs2decode(input: string) {
  const points: number[] = [];
  for (let i = 0; i < input.length; i++) {
    const cp = input.codePointAt(i)!;
    points.push(cp);
    if (cp > 0xffff) i++;
  }
  return points;
}

function ucs2encode(points: number[]) {
  let text = "";
  for (let i = 0; i < points.length; i += 4096) {
    text += String.fromCodePoint(...points.slice(i, i + 4096));
  }
  return text;
}

export const ucs2 = { decode: ucs2decode, encode: ucs2encode };
export const version = "2.1.0";

export function encode(input: string) {
  const points = ucs2decode(input);
  const out: string[] = [];
  for (const cp of points) {
    if (cp < 128) out.push(String.fromCharCode(cp));
  }
  const basic = out.length;
  if (basic) out.push("-");
  let handled = basic;
  let n = 128;
  let delta = 0;
  let bias = 72;
  while (handled < points.length) {
    let next = maxInt;
    for (const cp of points) {
      if (cp >= n && cp < next) next = cp;
    }
    if (next - n > (maxInt - delta) / (handled + 1)) overflow();
    delta += (next - n) * (handled + 1);
    n = next;
    for (const cp of points) {
      if (cp < n && ++delta > maxInt) overflow();
      if (cp !== n) continue;
      let rest = delta;
      for (let k = base; ; k += base) {
        const min = threshold(k, bias);
        if (rest < min) break;
        out.push(alphabet[min + ((rest - min) % (base - min))]);
        rest = Math.floor((rest - min) / (base - min));
      }
      out.push(alphabet[rest]);
      bias = adapt(delta, handled + 1, handled === basic);
      delta = 0;
      handled++;
    }
    delta++;
    n++;
  }
  return out.join("");
}

export function decode(input: string) {
  const length = input.length;
  const basic = Math.max(0, input.lastIndexOf("-"));
  const points: number[] = [];
  for (let pos = 0; pos < basic; pos++) {
    const cp = input.charCodeAt(pos);
    if (cp >= 128) throw new RangeError("Illegal input >= 0x80 (not a basic code point)");
    points.push(cp);
  }

  let n = 128;
  let bias = 72;
  let index = 0;
  let pos = basic ? basic + 1 : 0;
  while (pos < length) {
    const previous = index;
    let weight = 1;
    for (let k = base; ; k += base) {
      if (pos >= length) throw new RangeError("Invalid input");
      const c = input.charCodeAt(pos++);
      const digit = c >= 48 && c <= 57 ? c - 22 : (c | 32) - 97;
      if (digit < 0 || digit >= base || (digit > 25 && c > 57))
        throw new RangeError("Invalid input");
      if (digit > (maxInt - index) / weight) overflow();
      index += weight * digit;
      const min = threshold(k, bias);
      if (digit < min) break;
      weight *= base - min;
      if (weight > maxInt) overflow();
    }
    const count = points.length + 1;
    bias = adapt(index - previous, count, previous === 0);
    const step = Math.floor(index / count);
    if (n + step > maxInt) overflow();
    n += step;
    index %= count;
    points.splice(index++, 0, n);
  }
  return ucs2encode(points);
}

function convert(domain: string, map: (label: string) => string) {
  const parts = domain.split("@");
  const local = parts.length > 1 ? parts[0] + "@" : "";
  const name = parts.length > 1 ? parts[1] : parts[0];
  return local + name.split(/[.\u3002\uff0e\uff61]/).map(map).join(".");
}

export function toASCII(domain: string) {
  return convert(domain, (s) => /[^\x00-\x7f]/.test(s) ? "xn--" + encode(s) : s);
}

export function toUnicode(domain: string) {
  return convert(domain, (s) => s.startsWith("xn--") ? decode(s.slice(4).toLowerCase()) : s);
}

if (!process.noDeprecation && (process.execArgv.includes("--pending-deprecation") ||
    !/[\\/]node_modules[\\/]/.test(new Error().stack || ""))) {
  process.emitWarning(
    "The `punycode` module is deprecated. Please use a userland alternative instead.",
    "DeprecationWarning",
    "DEP0040",
  );
}

export default { version, ucs2, decode, encode, toASCII, toUnicode };
