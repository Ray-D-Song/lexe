// Run only the conditional entry points again with LEXE_PLATFORM=browser.
const loadFixture = require;
const fixtures = `${process.cwd()}/fixtures/test_modules`;
const browser = process.env.LEXE_PLATFORM === "browser";

it("require uses the debug main entry unless the browser platform is selected", () => {
  const resolveDebug = loadFixture(`${fixtures}/test-debug.js`);
  const entry = resolveDebug();
  const file = browser ? "browser.js" : "index.js";
  expect(entry.replace(/\\/g, "/")).toContain(`/elem-debug/src/${file}`);
});

it("require selects the uuid export for the current platform", () => {
  const entry = loadFixture(`${fixtures}/test-uuid.js`);
  const file = browser ? "commonjs-browser/index.js" : "index.js";
  expect(entry.replace(/\\/g, "/")).toContain(`/elem-uuid/dist/${file}`);
});
