/**
 * The `assert` module provides a set of assertion functions for verifying invariants.
 */
declare module "assert" {
  /**
   * An alias of {@link assert.ok}.
   * @param value The input that is checked for being truthy.
   */
  function assert(value: unknown, message?: string | Error): asserts value;
  namespace assert {
    type Message = string | Error;
    type ExpectedError = RegExp | object | ((err: unknown) => boolean);
    type AsyncBlock = Promise<unknown> | (() => Promise<unknown>);
    function ok(value: unknown, message?: Message): asserts value;
    function ifError(error: unknown): asserts error is null | undefined;
    function fail(message?: Message): never;
    function equal(actual: unknown, expected: unknown, message?: Message): void;
    function notEqual(actual: unknown, expected: unknown, message?: Message): void;
    function strictEqual<T>(actual: unknown, expected: T, message?: Message): asserts actual is T;
    function notStrictEqual(actual: unknown, expected: unknown, message?: Message): void;
    function deepEqual(actual: unknown, expected: unknown, message?: Message): void;
    function notDeepEqual(actual: unknown, expected: unknown, message?: Message): void;
    function deepStrictEqual<T>(actual: unknown, expected: T, message?: Message): asserts actual is T;
    function notDeepStrictEqual(actual: unknown, expected: unknown, message?: Message): void;
    function partialDeepStrictEqual(actual: unknown, expected: unknown, message?: Message): void;
    function throws(fn: () => unknown, expected?: ExpectedError | string, message?: Message): void;
    function doesNotThrow(fn: () => unknown, expected?: ExpectedError | string, message?: Message): void;
    function rejects(block: AsyncBlock, expected?: ExpectedError | string, message?: Message): Promise<void>;
    function doesNotReject(block: AsyncBlock, expected?: ExpectedError | string, message?: Message): Promise<void>;
    function match(value: string, pattern: RegExp, message?: Message): void;
    function doesNotMatch(value: string, pattern: RegExp, message?: Message): void;
    const strict: typeof assert;
  }
  export = assert;
}

declare module "node:assert" {
  import assert = require("assert");
  export = assert;
}

declare module "assert/strict" {
  import assert = require("assert");
  export = assert.strict;
}

declare module "node:assert/strict" {
  import assert = require("assert/strict");
  export = assert;
}
