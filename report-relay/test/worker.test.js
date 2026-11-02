// node --test report-relay/test
import { test } from "node:test";
import assert from "node:assert/strict";
import worker, { check, signature, body } from "../worker.js";

const report = {
  kind: "panic",
  message: "index out of bounds: the len is 3 but the index is 7",
  location: "crates/plugin/src/visual.rs:350:9",
  frames: ["0x16a369", "0x1730a4"],
  backtrace: "0: foo\n1: bar",
  log_tail: "activate: ...",
  meta: { plugin_version: "0.0.3", format: "VST3", os: "Windows 10.0 build 19045", arch: "x86_64", host_exe: "reaper.exe", sample_rate: 48000, max_block: 512 },
};

function fakeGitHub(existing) {
  const calls = [];
  globalThis.fetch = async (url, init = {}) => {
    calls.push({ url: String(url), method: init.method || "GET", body: init.body && JSON.parse(init.body) });
    if (String(url).includes("/search/issues")) return Response.json({ items: existing ? [{ number: 7 }] : [] });
    if (String(url).endsWith("/comments")) return Response.json({ html_url: "https://github.com/x/y/issues/7#c1" });
    return Response.json({ html_url: "https://github.com/x/y/issues/8", number: 8 });
  };
  return calls;
}

const env = { REPO: "dataO1/mesh-vst", GITHUB_TOKEN: "t" };
const post = (b) => new Request("https://relay/report", { method: "POST", body: typeof b === "string" ? b : JSON.stringify(b) });

test("check rejects bad reports", () => {
  assert.equal(check(report), null);
  assert.match(check({ ...report, kind: "x" }), /kind/);
  assert.match(check({ kind: "bug", meta: {} }), /message/);
});

test("same crash, same signature; numbers do not matter", async () => {
  const a = await signature(report);
  const b = await signature({ ...report, message: "index out of bounds: the len is 4 but the index is 9" });
  const c = await signature({ ...report, frames: ["0x1"] });
  assert.equal(a, b);
  assert.notEqual(a, c);
});

test("body carries meta, frames, sig and stays under the limit", async () => {
  const b = body({ ...report, log_tail: "x".repeat(200000) }, "abc");
  assert.match(b, /reaper\.exe/);
  assert.match(b, /0x16a369/);
  assert.match(b, /sig:abc/);
  assert.ok(b.length <= 60100);
});

test("new crash opens an issue with labels", async () => {
  const calls = fakeGitHub(false);
  const res = await worker.fetch(post(report), env);
  assert.equal(res.status, 200);
  const j = await res.json();
  assert.equal(j.issue, 8);
  const create = calls.find((c) => c.method === "POST");
  assert.deepEqual(create.body.labels, ["report", "panic"]);
  assert.match(create.body.title, /^\[panic\] index out of bounds/);
});

test("known crash becomes a comment", async () => {
  const calls = fakeGitHub(true);
  const j = await (await worker.fetch(post(report), env)).json();
  assert.equal(j.duplicate, true);
  assert.ok(calls.some((c) => c.url.endsWith("/issues/7/comments")));
});

test("bug reports always open a new issue", async () => {
  const calls = fakeGitHub(true);
  const j = await (await worker.fetch(post({ ...report, kind: "bug", note: "the knob sticks" }), env)).json();
  assert.equal(j.duplicate, false);
  assert.ok(!calls.some((c) => c.url.includes("/search/")));
});

test("rejects junk, oversize and rate-limited requests", async () => {
  assert.equal((await worker.fetch(post("{nope"), env)).status, 400);
  assert.equal((await worker.fetch(post("x".repeat(600 * 1024)), env)).status, 413);
  const limited = { ...env, RATE_LIMITER: { limit: async () => ({ success: false }) } };
  assert.equal((await worker.fetch(post(report), limited)).status, 429);
  assert.equal((await worker.fetch(new Request("https://relay/x"), env)).status, 404);
});
