import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

// Every Margin surface is native since N7a; the WebView2 front end stays a static stub until N8b.
test("index.html is a static stub that loads no script", () => {
  const html = readFileSync(new URL("../index.html", import.meta.url), "utf8");
  assert.doesNotMatch(html, /<script/i);
});
