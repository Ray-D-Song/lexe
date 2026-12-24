import { createRequire } from "node:module";

const load = createRequire(import.meta.url);

async function main() {
  console.log(1);
  await new Promise((res) => setTimeout(res, 5));
  console.log(2);

  setTimeout(() => {
    console.log(3);
    setTimeout(async () => {
      console.log(4);
      await new Promise((res) => setTimeout(res, 5));
      console.log(5);

      try {
        load("./handler.mjs");
      } catch (err) {
        console.log(err.code);
      }
      await import("./handler.mjs");

      console.log(6);
    }, 5);
  }, 5);
}

main();
