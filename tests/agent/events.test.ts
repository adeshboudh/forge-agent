import { test } from "node:test";
import assert from "node:assert/strict";

import { isDurable, assertNever } from "../../src/agent/events.ts";
import type { AgentEvent, EventPayload } from "../../src/agent/events.ts";

/** Attach the envelope so tests can talk in payloads. */
function ev(payload: EventPayload, seq = 0): AgentEvent {
  return { ...payload, seq, ts: "2026-08-16T00:00:00.000Z", turn: 0 };
}

test("streaming deltas are not persisted", () => {
  assert.equal(isDurable(ev({ type: "assistant.delta", text: "hel" })), false);
  assert.equal(isDurable(ev({ type: "tool.output", id: "t1", chunk: "..." })), false);
});

test("assembled messages and tool results are persisted", () => {
  assert.equal(isDurable(ev({ type: "assistant.message", text: "hello", final: true })), true);
  assert.equal(
    isDurable(ev({ type: "tool.result", id: "t1", ok: true, durationMs: 3, truncated: false })),
    true,
  );
});

test("a streamed turn collapses to its durable events", () => {
  // What a real turn looks like coming off the runtime: the model streams
  // three chunks, then the assembled message is emitted.
  const stream: AgentEvent[] = [
    ev({ type: "run.start", input: "hi", cwd: "/repo", provider: "fake", model: "fake-1" }, 0),
    ev({ type: "assistant.delta", text: "he" }, 1),
    ev({ type: "assistant.delta", text: "ll" }, 2),
    ev({ type: "assistant.delta", text: "o" }, 3),
    ev({ type: "assistant.message", text: "hello", final: true }, 4),
    ev({ type: "run.end", reason: "final_response" }, 5),
  ];

  const persisted = stream.filter(isDurable).map((e) => e.type);
  assert.deepEqual(persisted, ["run.start", "assistant.message", "run.end"]);

  // The point of the split: the log is three lines, not six, and the text
  // survives intact in the assembled message.
  assert.equal(stream.filter(isDurable).length, 3);
});

test("exhaustive switches narrow to never", () => {
  // This is the compile-time guarantee, exercised at runtime. If a new variant
  // is added to EventPayload and this switch is not updated, `tsc --noEmit`
  // fails on the assertNever call below -- that failure is the actual feature.
  function describe(event: AgentEvent): string {
    switch (event.type) {
      case "run.start": return `run.start ${event.model}`;
      case "run.end": return `run.end ${event.reason}`;
      case "user.message": return "user.message";
      case "assistant.delta": return "assistant.delta";
      case "assistant.message": return `assistant.message final=${event.final}`;
      case "tool.call": return `tool.call ${event.tool}`;
      case "tool.output": return "tool.output";
      case "tool.result": return `tool.result ok=${event.ok}`;
      case "approval.required": return `approval.required ${event.tool}`;
      case "approval.decision": return `approval.decision ${event.decision}`;
      case "usage": return `usage ${event.inputTokens}`;
      case "error": return `error ${event.category}`;
      default: return assertNever(event);
    }
  }

  assert.equal(describe(ev({ type: "run.end", reason: "max_turns" })), "run.end max_turns");
  assert.equal(
    describe(ev({ type: "tool.call", id: "t1", tool: "read_file", args: {} })),
    "tool.call read_file",
  );
});

test("assertNever throws when reached at runtime", () => {
  // Reachable only if bad data arrives from disk -- a hand-edited or
  // forward-version session file. Should fail loudly, per section 18.
  const bogus = { type: "not.a.real.event" } as unknown as never;
  assert.throws(() => assertNever(bogus), /Unhandled event variant/);
});
