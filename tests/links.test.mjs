import { test } from "node:test";
import assert from "node:assert/strict";
import ts from "../apps/desktop/node_modules/typescript/lib/typescript.js";
import { readFileSync } from "node:fs";
const source = readFileSync(
  new URL("../apps/desktop/src/links.ts", import.meta.url),
  "utf8",
);
const load = (text) =>
  import(
    `data:text/javascript;base64,${Buffer.from(ts.transpile(text, { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 })).toString("base64")}`
  );
const { importableLinks } = await load(source);
const {
  duration,
  limitToMegabytes,
  megabytesToLimit,
  progressPercent,
  sizeInMegabytes,
  waitingLabel,
} = await load(
  readFileSync(
    new URL("../apps/desktop/src/format.ts", import.meta.url),
    "utf8",
  ),
);
test("time left is readable at every scale", () => {
  for (const [seconds, text] of [
    [0, "0s"],
    [59.2, "1m 00s"],
    [249, "4m 09s"],
    [3900, "1h 05m"],
    [100000, "1d 03h"],
    [NaN, ""],
    [-1, ""],
  ])
    assert.equal(duration(seconds), text);
});
test("speed limits survive the round trip between MB/s and saved bytes", () => {
  for (const text of ["0", "0.5", "2", "12.25"])
    assert.equal(limitToMegabytes(megabytesToLimit(text)), text);
  assert.equal(megabytesToLimit("1,5"), 1.5 * 1024 * 1024);
  assert.equal(megabytesToLimit(""), 0);
  // A tiny positive number must not silently become "no limit".
  assert.equal(megabytesToLimit("0.0000001"), 1024);
  for (const text of ["-1", "fast", "Infinity"])
    assert.equal(megabytesToLimit(text), null);
});
test("update progress never shows more than was published", () => {
  assert.equal(progressPercent(0, 100), 0);
  assert.equal(progressPercent(999, 1000), 99);
  assert.equal(progressPercent(1000, 1000), 100);
  assert.equal(progressPercent(2000, 1000), 100);
  assert.equal(progressPercent(5, 0), 0);
  assert.equal(sizeInMegabytes(31_457_280), "30.0 MB");
  assert.equal(sizeInMegabytes(-1), "0.0 MB");
});
test("a waiting download says what it is waiting for", () => {
  assert.equal(waitingLabel(0), "Waiting for connection");
  assert.equal(waitingLabel(429), "Waiting for server");
  assert.equal(waitingLabel(undefined), "Waiting for server");
  assert.equal(waitingLabel(502), "Server error, retrying");
});
test("URI-list imports preserve signed links, deduplicate and exclude comments, credentials and other protocols", () => {
  assert.equal(
    importableLinks(
      "# browser export\r\nhttps://example.org/a?token=secret\r\nfile:///C:/secret\nhttps://user:password@example.org/a\nhttps://example.org/a?token=secret\nhttp://example.org/b",
    ),
    "https://example.org/a?token=secret\nhttp://example.org/b",
  );
});
test("oversized clipboard and drop payloads are rejected before review", () => {
  assert.equal(importableLinks("x".repeat(1_048_577)), "");
  assert.equal(
    importableLinks(Array(1001).fill("https://example.org/a").join("\n")),
    "",
  );
  assert.equal(importableLinks("https://example.org/" + "x".repeat(16384)), "");
  assert.equal(importableLinks("some prose https://example.org/a"), "");
});
