# Running TypeScript with Lexe

Lexe runs `.ts`, `.mts` and `.cts` files directly by stripping erasable TypeScript syntax. Use `.mts` for ES modules and `.cts` for CommonJS. Lexe applies its normal module detection rules to `.ts` files.

Save the following example as `greet.mts` and run `lexe greet.mts`.

```ts
const user: { name: string } = { name: "Ada" };
console.log(`Hello, ${user.name as string}!`);
```

The loader removes type annotations, type-only declarations and assertions without checking types. Run `tsc --noEmit` separately to check your project. Syntax that needs JavaScript generation, such as enums and constructor parameter properties, requires a build step for direct execution. Precompile JSX and TSX as well. For programmatic stripping, see [`node:module`](compatibility.md#nodemodule).

Install [`lexe-types`](../types/package.json) for Lexe's runtime API definitions.

```shell
npm install -D lexe-types
```
