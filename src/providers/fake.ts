/**
 * A provider that returns a script instead of calling a model.
 *
 * ARCHITECTURE.md section 20 mentions a fake provider as a testing technique.
 * We write it *first*, before any real adapter, and that ordering is a design
 * decision worth stating.
 *
 * The tempting order is to wire up a real API immediately -- you get a reply
 * on day one and it feels like progress. But then the agent loop can only be
 * exercised by paying for nondeterministic calls, and every failure is
 * ambiguous: bad dispatcher, or the model having an off day?
 *
 * With this in place, the loop, the session store, and the CLI are all
 * deterministic and free to test. When the real adapter arrives, the loop is
 * already known-good, so any new failure is provably in the adapter.
 *
 * It is also the only way to test the paths that real models reach rarely and
 * unpredictably: malformed arguments, a hallucinated tool name, hitting the
 * turn cap, a mid-run cancellation.
 */

import type {
  LLMProvider,
  ModelRequest,
  ModelResponse,
  ModelToolCall,
  ProviderCapabilities,
} from "./provider.ts";

/** A scripted turn. Fields left out get sensible defaults. */
export type FakeTurn = Partial<ModelResponse> & { text?: string };

export interface FakeProvider extends LLMProvider {
  /**
   * Every request received, in order.
   *
   * This is how the context builder gets tested: assert on what the harness
   * *sent*, not only on what it did with the reply. Without this, a builder
   * that silently drops the system prompt still passes every loop test.
   */
  readonly requests: ModelRequest[];
  /** Scripted turns not yet consumed. */
  remaining(): number;
}

// --- script helpers --------------------------------------------------------
// These exist so tests read as a transcript rather than as object literals.

/** A final answer: text, no tool calls, run ends. */
export function says(text: string): FakeTurn {
  return { text, toolCalls: [], stopReason: "stop" };
}

/** A tool request. Ids are generated when omitted. */
export function callsTool(name: string, args: unknown, id?: string): FakeTurn {
  return {
    text: "",
    toolCalls: [{ id: id ?? "", name, args }],
    stopReason: "tool_calls",
  };
}

/** Several tools requested in one turn -- the parallel-tool-call path. */
export function callsTools(...calls: Array<{ name: string; args: unknown; id?: string }>): FakeTurn {
  return {
    text: "",
    toolCalls: calls.map((c) => ({ id: c.id ?? "", name: c.name, args: c.args })),
    stopReason: "tool_calls",
  };
}

// --- the provider ----------------------------------------------------------

export interface FakeProviderOptions {
  id?: string;
  capabilities?: Partial<ProviderCapabilities>;
  /** Injected failure, for testing the runtime's error handling. */
  failWith?: Error;
}

export function fakeProvider(
  script: readonly FakeTurn[],
  options: FakeProviderOptions = {},
): FakeProvider {
  const requests: ModelRequest[] = [];
  let index = 0;
  let callCounter = 0;

  return {
    id: options.id ?? "fake",
    requests,

    remaining() {
      return Math.max(0, script.length - index);
    },

    capabilities(): ProviderCapabilities {
      return {
        toolCalling: true,
        streaming: false,
        reasoning: false,
        vision: false,
        maxContextTokens: 128_000,
        ...options.capabilities,
      };
    },

    async generate(request: ModelRequest): Promise<ModelResponse> {
      requests.push(request);

      if (options.failWith) throw options.failWith;

      // Honour cancellation the way a real adapter must: the runtime may
      // abort between turns, and a fake that ignores the signal would let
      // cancellation tests pass without the loop actually being interruptible.
      request.signal?.throwIfAborted();

      const turn = script[index++];
      if (!turn) {
        // Loud on purpose. Running past the script means the loop took a turn
        // the test did not anticipate -- usually the bug the test was written
        // to catch. Returning a silent default would hide it.
        throw new Error(
          `fakeProvider script exhausted after ${script.length} turn(s); ` +
            `the runtime asked for turn ${index}. Either the loop failed to ` +
            `stop, or the script is missing a turn.`,
        );
      }

      // Fill in ids the script left blank, so tests can write tool calls
      // without inventing correlation ids by hand.
      const toolCalls: ModelToolCall[] = (turn.toolCalls ?? []).map((call) => ({
        ...call,
        id: call.id || `call_${++callCounter}`,
      }));

      return {
        text: turn.text ?? "",
        toolCalls,
        // Infer the stop reason when unstated: tool calls mean "call me again".
        stopReason: turn.stopReason ?? (toolCalls.length > 0 ? "tool_calls" : "stop"),
        usage: turn.usage ?? { inputTokens: 0, outputTokens: 0 },
        raw: turn.raw,
      };
    },
  };
}
