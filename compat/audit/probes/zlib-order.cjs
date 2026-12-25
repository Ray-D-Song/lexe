"use strict";
// Observe work scheduled by the entry script, before any unrelated await.
// Ending a stream explicitly can mask a flush/drain ordering regression.
const stream = require("node:zlib").createDeflate({ level: 0, highWaterMark: 16 });
const events = [];
const accepted = stream.write(Buffer.alloc(10240, 120));
stream.on("data", () => {});
stream.flush(() => events.push(["flush", stream.writableNeedDrain]));
stream.on("drain", () => events.push(["drain", stream.writableNeedDrain]));
process.once("exit", () => console.log("@@audit " + JSON.stringify({ accepted, events })));
