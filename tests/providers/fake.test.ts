import { test } from "node:test";
import assert from "node:assert/strict";

import { fakeProvider, says, callsTool, callsTools } from "../../src/providers/fake.ts";
import type { ModelRequest } from "../../src/providers/provider.ts";

function request(overrides: Partial<ModelRequest> = {}): ModelRequest {
  return {
    messages: [{ role: "user", content: "hi" }],
    tools: [],
    model: "fake-1",
    ...overrides,
  };
}

test("returns scripted turns in order", async () => {
  const provider = fakeProvider([
    callsTool("read_file", { path: "a.ts" }),
    says("Done."),
  ]);

  const first = await provider.generate(request());
  assert.equal(first.stopReason, "tool_calls");
  assert.equal(first.toolCalls[0]?.name, "read_file");
  assert.deepEqual(first.toolCalls[0]?.args, { path: "a.ts" });

  const second = await provider.generate(request());
  assert.equal(second.stopReason, "stop");
  assert.equal(second.text, "Done.");
  assert.equal(second.toolCalls.length, 0);

  assert.equal(provider.remaining(), 0);
});

test("generates correlation ids when the script omits them", async () => {
  const provider = fakeProvider([
    callsTools({ name: "grep", args: { q: "a" } }, { name: "grep", args: { q: "b" } }),
  ]);

  const response = await provider.generate(request());
  const ids = response.toolCalls.map((c) => c.id);

  assert.deepEqual(ids, ["call_1", "call_2"]);
  // Ids must be distinct or results cannot be matched back to their calls.
  assert.equal(new Set(ids).size, 2);
});

test("explicit ids are preserved", async () => {
  const provider = fakeProvider([callsTool("read_file", {}, "t1")]);
  const response = await provider.generate(request());
  assert.equal(response.toolCalls[0]?.id, "t1");
});

test("records every request for context-builder assertions", async () => {
  const provider = fakeProvider([says("ok")]);

  await provider.generate(
    request({
      messages: [
        { role: "system", content: "You are forge." },
        { role: "user", content: "read package.json" },
      ],
      tools: [{ name: "read_file", description: "Read a file.", parameters: { type: "object" } }],
    }),
  );

  assert.equal(provider.requests.length, 1);
  // Asserting on what was *sent* is the point: a context builder that drops
  // the system prompt would still pass every assertion about the reply.
  assert.equal(provider.requests[0]?.messages[0]?.role, "system");
  assert.equal(provider.requests[0]?.tools[0]?.name, "read_file");
});

test("running past the script fails loudly", async () => {
  const provider = fakeProvider([says("only one turn")]);
  await provider.generate(request());

  // A silent default here would mask the bug this test exists to catch: a
  // loop that failed to stop when the model returned no tool calls.
  await assert.rejects(() => provider.generate(request()), /script exhausted/);
});

test("stop reason is inferred when unstated", async () => {
  const provider = fakeProvider([
    { text: "thinking", toolCalls: [{ id: "x", name: "grep", args: {} }] },
    { text: "final" },
  ]);

  assert.equal((await provider.generate(request())).stopReason, "tool_calls");
  assert.equal((await provider.generate(request())).stopReason, "stop");
});

test("cancellation is honoured between turns", async () => {
  const controller = new AbortController();
  const provider = fakeProvider([says("never reached")]);
  controller.abort();

  // A fake that ignored the signal would let cancellation tests pass while
  // the loop remained uninterruptible in production.
  await assert.rejects(() => provider.generate(request({ signal: controller.signal })));
  assert.equal(provider.remaining(), 1, "an aborted call must not consume a turn");
});

test("injected failures exercise the runtime's error path", async () => {
  const provider = fakeProvider([says("unused")], {
    failWith: new Error("502 Bad Gateway"),
  });

  await assert.rejects(() => provider.generate(request()), /502 Bad Gateway/);
});

test("capabilities are overridable per test", () => {
  const provider = fakeProvider([], { capabilities: { toolCalling: false } });
  assert.equal(provider.capabilities().toolCalling, false);
  assert.equal(provider.capabilities().streaming, false);
});

test("the fake omits stream, and callers can detect that structurally", () => {
  const provider = fakeProvider([]);
  // Structural typing gives a compile-time-checked `hasattr`.
  assert.equal(typeof provider.stream, "undefined");
});
