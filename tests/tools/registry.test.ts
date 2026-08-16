import { test } from "node:test";
import assert from "node:assert/strict";
import { z } from "zod";

import { ToolRegistry } from "../../src/tools/registry.ts";
import { defineTool, ok } from "../../src/tools/tool.ts";

function stub(name: string) {
  return defineTool({
    name,
    description: `Stub ${name}.`,
    risk: "read_only",
    schema: z.object({ v: z.string() }),
    async execute(args) {
      return ok(`${name}:${args.v}`);
    },
  });
}

test("registers and retrieves tools", async () => {
  const registry = new ToolRegistry();
  registry.register(stub("alpha"));

  const tool = registry.get("alpha");
  assert.ok(tool);
  assert.equal((await tool.execute({ v: "x" }, undefined as never)).output, "alpha:x");
});

test("duplicate registration fails loudly", () => {
  const registry = new ToolRegistry();
  registry.register(stub("alpha"));

  // Startup-time programming error, not model input. Section 18 wants internal
  // invariant violations to throw rather than degrade.
  assert.throws(() => registry.register(stub("alpha")), /already registered/);
});

test("unknown tools return undefined instead of throwing", () => {
  const registry = new ToolRegistry();
  registry.register(stub("alpha"));

  // Models hallucinate tool names. That is recoverable, so the dispatcher
  // gets to decide -- the registry does not end the run on its behalf.
  assert.equal(registry.get("hallucinated"), undefined);
  assert.equal(registry.has("hallucinated"), false);
});

test("preserves registration order", () => {
  const registry = new ToolRegistry();
  registry.registerAll([stub("gamma"), stub("alpha"), stub("beta")]);

  assert.deepEqual(registry.names(), ["gamma", "alpha", "beta"]);
  assert.equal(registry.size, 3);
});

test("registerAll is atomic per tool and reports the offender", () => {
  const registry = new ToolRegistry();
  registry.register(stub("alpha"));

  assert.throws(() => registry.registerAll([stub("beta"), stub("alpha")]), /alpha/);
  // beta landed before the failure -- worth knowing rather than assuming.
  assert.equal(registry.has("beta"), true);
});

test("schemas are provider-neutral", () => {
  const registry = new ToolRegistry();
  registry.register(stub("alpha"));

  const [schema] = registry.schemas();
  assert.ok(schema);
  assert.deepEqual(Object.keys(schema).sort(), ["description", "name", "parameters"]);
  assert.equal(schema.name, "alpha");
  // No `function` wrapper, no `type: "function"` -- that shaping belongs to
  // the provider adapter, not here.
  assert.equal((schema.parameters as { type: string }).type, "object");
});
