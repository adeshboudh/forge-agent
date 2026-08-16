import { test } from "node:test";
import assert from "node:assert/strict";
import { z } from "zod";

import { defineTool, truncate, ok, fail } from "../../src/tools/tool.ts";
import type { Tool, ToolContext } from "../../src/tools/tool.ts";

function ctx(overrides: Partial<ToolContext> = {}): ToolContext {
  return {
    cwd: "/repo",
    workspaceRoot: "/repo",
    signal: new AbortController().signal,
    limits: { maxOutputBytes: 1024 },
    emitOutput: () => {},
    ...overrides,
  };
}

const echo = defineTool({
  name: "echo",
  description: "Echo text back, optionally repeated.",
  risk: "read_only",
  schema: z.object({
    text: z.string(),
    times: z.number().int().min(1).max(5).default(1),
  }),
  async execute(args) {
    // args is typed here: args.text is string, args.times is number.
    return ok(args.text.repeat(args.times));
  },
});

test("valid arguments reach the handler already typed", async () => {
  const result = await echo.execute({ text: "ab", times: 3 }, ctx());
  assert.equal(result.ok, true);
  assert.equal(result.output, "ababab");
});

test("defaults are applied by the schema, not the handler", async () => {
  const result = await echo.execute({ text: "hi" }, ctx());
  assert.equal(result.output, "hi");
});

test("invalid arguments fail as data, never as a throw", async () => {
  // The whole point: the model sent garbage, and the run must survive it.
  const result = await echo.execute({ text: 42 }, ctx());

  assert.equal(result.ok, false);
  assert.match(result.error ?? "", /Invalid arguments for echo/);
  // The message must name the field so the next turn can self-correct.
  assert.match(result.error ?? "", /text/);
  assert.equal(result.metadata?.validation, true);
});

test("constraint violations are reported, not clamped", async () => {
  const result = await echo.execute({ text: "x", times: 99 }, ctx());
  assert.equal(result.ok, false);
  assert.match(result.error ?? "", /times/);
});

test("missing arguments entirely are handled", async () => {
  for (const bad of [undefined, null, "not an object", []]) {
    const result = await echo.execute(bad, ctx());
    assert.equal(result.ok, false, `expected failure for ${JSON.stringify(bad)}`);
  }
});

test("JSON Schema is generated from the same declaration that validates", () => {
  const schema = echo.parameters as {
    type: string;
    properties: Record<string, unknown>;
    required?: string[];
  };

  assert.equal(schema.type, "object");
  assert.deepEqual(Object.keys(schema.properties).sort(), ["text", "times"]);
  // `times` has a default, so the model is not required to send it.
  assert.deepEqual(schema.required, ["text"]);
});

test("heterogeneous tools share one registry type", () => {
  // This is the variance problem the erased `Tool` interface exists to solve.
  // With `Tool<TArgs>` this array would not typecheck.
  const other = defineTool({
    name: "count",
    description: "Count to n.",
    risk: "read_only",
    schema: z.object({ n: z.number() }),
    async execute(args) {
      return ok(String(args.n));
    },
  });

  const registry: Map<string, Tool> = new Map([echo, other].map((t) => [t.name, t]));
  assert.deepEqual([...registry.keys()].sort(), ["count", "echo"]);
});

test("truncate marks what it cut instead of dropping silently", () => {
  const small = truncate("hello", { maxOutputBytes: 1024 });
  assert.equal(small.truncated, false);
  assert.equal(small.text, "hello");

  const big = truncate("x".repeat(5000), { maxOutputBytes: 100 });
  assert.equal(big.truncated, true);
  assert.match(big.text, /\[truncated: 5000 bytes exceeded the 100 byte limit\]/);
  // The notice is appended, so the kept portion is exactly the limit.
  assert.equal(big.text.indexOf("[truncated"), 100 + 2);
});

test("result helpers omit absent fields", () => {
  assert.deepEqual(ok("out"), { ok: true, output: "out" });
  assert.deepEqual(fail("bad"), { ok: false, error: "bad" });
  assert.deepEqual(ok("out", { a: 1 }), { ok: true, output: "out", metadata: { a: 1 } });
});

test("cancellation is visible to the tool", async () => {
  const controller = new AbortController();
  const slow = defineTool({
    name: "slow",
    description: "Checks the signal.",
    risk: "read_only",
    schema: z.object({}),
    async execute(_args, c) {
      return c.signal.aborted ? fail("cancelled") : ok("finished");
    },
  });

  assert.equal((await slow.execute({}, ctx({ signal: controller.signal }))).ok, true);

  controller.abort();
  const after = await slow.execute({}, ctx({ signal: controller.signal }));
  assert.equal(after.ok, false);
  assert.equal(after.error, "cancelled");
});
