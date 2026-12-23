import test from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";

async function loadWorker(relative) {
  // Worker files are ES modules; use a data URL so no runtime/package metadata is needed.
  const text = await readFile(new URL(relative, import.meta.url), "utf8");
  return (await import("data:text/javascript;base64," + Buffer.from(text).toString("base64"))).default;
}

test("scheduler control routes reject missing or wrong credentials", async () => {
  const worker = await loadWorker("../cron-worker/worker.js");
  assert.equal((await worker.fetch(new Request("https://example.invalid/health"), {})).status, 200);
  assert.equal((await worker.fetch(new Request("https://example.invalid/run?cron=example"), {})).status, 403);
  assert.equal((await worker.fetch(new Request("https://example.invalid/alert", { method: "POST", body: "{}" }), { CRON_SECRET: "synthetic-example-only" })).status, 403);
});

test("relay rejects unauthenticated requests and unsafe upload destinations without fetching", async () => {
  const worker = await loadWorker("../dm-relay/worker.js");
  const original = globalThis.fetch;
  let calls = 0;
  globalThis.fetch = async () => { calls++; throw new Error("unexpected outbound fetch"); };
  try {
    const env = { RELAY_KEY: "synthetic-example-only" };
    assert.equal((await worker.fetch(new Request("https://example.invalid/p/videos"), env)).status, 403);
    for (const target of ["http://dailymotion.com/upload", "https://example.invalid/upload", "https://user:pass@dailymotion.com/upload", "https://dailymotion.com:8443/upload"]) {
      const req = new Request("https://example.invalid/u?to=" + encodeURIComponent(target), { headers: { "X-Relay-Key": env.RELAY_KEY } });
      assert.equal((await worker.fetch(req, env)).status, 400);
    }
    assert.equal(calls, 0);
  } finally {
    globalThis.fetch = original;
  }
});

test("relay never follows redirects and strips its control header", async () => {
  const worker = await loadWorker("../dm-relay/worker.js");
  const original = globalThis.fetch;
  let captured;
  globalThis.fetch = async (target, options) => {
    captured = { target, redirect: options.redirect, hasControl: options.headers.has("x-relay-key") };
    return new Response("", { status: 302, headers: { Location: "https://example.invalid/" } });
  };
  try {
    const response = await worker.fetch(new Request("https://example.invalid/p/videos", { headers: { "X-Relay-Key": "synthetic-example-only" } }), { RELAY_KEY: "synthetic-example-only" });
    assert.equal(response.status, 502);
    assert.equal(captured.redirect, "manual");
    assert.equal(captured.hasControl, false);
  } finally {
    globalThis.fetch = original;
  }
});
