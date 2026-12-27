// Capture intrinsic methods before user code runs. Using call.bind also
// avoids spreading rest parameters through a user-modified array iterator.
type Method = (...args: any[]) => any;
const uncurry = (method: Method): Method => Function.call.bind(method);
export const ArrayFrom = Array.from.bind(Array);
export const ArrayPrototypeFilter = uncurry(Array.prototype.filter);
export const ArrayPrototypeJoin = uncurry(Array.prototype.join);
export const ArrayPrototypeMap = uncurry(Array.prototype.map);
export const ArrayPrototypePop = uncurry(Array.prototype.pop);
export const ArrayPrototypePush = uncurry(Array.prototype.push);
export const ArrayPrototypeReverse = uncurry(Array.prototype.reverse);
export const ArrayPrototypeShift = uncurry(Array.prototype.shift);
export const ArrayPrototypeUnshift = uncurry(Array.prototype.unshift);
export const ArrayPrototypeIndexOf = uncurry(Array.prototype.indexOf);
export const ArrayPrototypeSplice = uncurry(Array.prototype.splice);
export const ArrayPrototypeToSorted = uncurry(Array.prototype.toSorted);
export const ArrayPrototypeSome = uncurry(Array.prototype.some);
export const Boolean = globalThis.Boolean;
export function DateNow() { return Date.now(); }
export const FunctionPrototypeBind = uncurry(Function.prototype.bind);
export const FunctionPrototypeCall = uncurry(Function.prototype.call);
export function MathCeil(n) { return Math.ceil(n); }
export function MathFloor(n) { return Math.floor(n); }
export const MathMax = Math.max;
export function MathMaxApply(arr) { return Math.max.apply(null, arr); }
export function NumberIsFinite(n) { return Number.isFinite(n); }
export function NumberIsInteger(n) { return Number.isInteger(n); }
export function NumberIsNaN(n) { return Number.isNaN(n); }
export function ObjectDefineProperty(o, k, d) { return Object.defineProperty(o, k, d); }
export function ObjectDefineProperties(o, d) { return Object.defineProperties(o, d); }
export function ObjectEntries(o) { return Object.entries(o); }
export function ObjectSetPrototypeOf(o, p) { return Object.setPrototypeOf(o, p); }
export function ObjectPrototypeHasOwnProperty(o, k) { return Object.prototype.hasOwnProperty.call(o, k); }
export function RegExpPrototypeExec(re, s) { return re.exec(s); }
export function RegExpPrototypeSymbolSplit(re, s, limit) { return s.split(re, limit); }
/** Iterable of Unicode code points (matches Node SafeStringIterator). */
export function SafeStringIterator(s: string) {
  // Support both `new SafeStringIterator(s)` and `SafeStringIterator(s)`.
  if (!(this instanceof (SafeStringIterator as any))) {
    return new (SafeStringIterator as any)(s);
  }
  this._s = String(s);
  this._i = 0;
  return this;
}
// Use globalThis.Symbol to avoid TDZ if bundler reorders our Symbol export.
(SafeStringIterator as any).prototype[globalThis.Symbol.iterator] = function () {
  return this;
};
(SafeStringIterator as any).prototype.next = function () {
  if (this._i >= this._s.length) {
    return { value: undefined, done: true };
  }
  const cp = this._s.codePointAt(this._i)!;
  const ch = String.fromCodePoint(cp);
  this._i += ch.length;
  return { value: ch, done: false };
};
export function SafeMap(entries) { return new Map(entries); }
export const StringFromCharCode = String.fromCharCode;
export const StringPrototypeCharCodeAt = uncurry(String.prototype.charCodeAt);
export const StringPrototypeCodePointAt = uncurry(String.prototype.codePointAt);
export const StringPrototypeEndsWith = uncurry(String.prototype.endsWith);
export const StringPrototypeIncludes = uncurry(String.prototype.includes);
export const StringPrototypeRepeat = uncurry(String.prototype.repeat);
export const StringPrototypeReplaceAll = uncurry(String.prototype.replaceAll);
export const StringPrototypeSlice = uncurry(String.prototype.slice);
export const StringPrototypeSplit = uncurry(String.prototype.split);
export const StringPrototypeStartsWith = uncurry(String.prototype.startsWith);
export const StringPrototypeToLowerCase = uncurry(String.prototype.toLowerCase);
export const StringPrototypeTrim = uncurry(String.prototype.trim);
export const StringPrototypeNormalize = uncurry(String.prototype.normalize);
export const Symbol = globalThis.Symbol;
export const SymbolAsyncIterator = Symbol.asyncIterator;
export const SymbolDispose = Symbol.dispose || Symbol.for('nodejs.dispose');
export const Promise = globalThis.Promise;
export function PromiseReject(r) { return Promise.reject(r); }
