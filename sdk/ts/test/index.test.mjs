import test from "node:test";
import assert from "node:assert/strict";
import { PassThrough } from "node:stream";
import { Host, run, verdict } from "../dist/index.js";

test("run dispatches check job and host call", async () => {
  const input = new PassThrough();
  const output = new PassThrough();
  const chunks = [];
  output.on("data", (c) => chunks.push(c.toString("utf8")));

  input.write(JSON.stringify({ job: "j1", kind: "hello" }) + "\n");
  input.write(JSON.stringify({ job: "j2", kind: "check", ref: "nginx:latest" }) + "\n");
  input.write(JSON.stringify({ call: "c1", result: 4 }) + "\n");
  input.end();

  await run(async (job, host) => {
    if (job.kind === "check" && job.ref?.endsWith(":latest")) {
      const prev = await host.storeGet("blocked");
      assert.equal(prev, 4);
      return verdict.block("pin a tag");
    }
    return verdict.allow();
  }, { input, output });

  const lines = chunks.join("").trim().split("\n").map((l) => JSON.parse(l));
  assert.equal(lines.length, 3);
  assert.equal(lines[2].result.answer, "block");
});

test("concurrent calls each get their own reply, with a job in between", { timeout: 5000 }, async () => {
  const input = new PassThrough();
  const host = new Host(input, new PassThrough());
  const both = Promise.all([host.containersList(), host.imagesList()]);
  input.end('{"job":"j1","kind":"event"}\n{"call":"c1","result":"ctr"}\n{"call":"c2","result":"img"}\n');
  assert.deepEqual(await both, ["ctr", "img"]);
});
