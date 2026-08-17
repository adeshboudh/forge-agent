/**
 * The provider contract.
 *
 * ARCHITECTURE.md sections 3.1 and 7: the runtime speaks one normalized
 * protocol, and every vendor-specific detail lives behind an adapter. If a
 * field name in this file ever mirrors one vendor's wire format, the
 * abstraction has already leaked.
 *
 * The test for whether this boundary holds: adding a provider should touch
 * exactly one new file and change nothing else.
 */

import type { ToolSchema } from "../tools/registry.ts";

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

/**
 * A tool call as proposed by the model.
 *
 * `args` is `unknown` on purpose and stays that way until a tool's Zod schema
 * parses it. Providers hand us whatever the model emitted -- often a JSON
 * string that does not parse, or an object missing required fields.
 */
export interface ModelToolCall {
  /** Provider-supplied where available; synthesised by the adapter otherwise. */
  id: string;
  name: string;
  args: unknown;
}

/**
 * The normalized conversation format.
 *
 * NAIVE VERSION -- deliberately.
 *
 * Providers disagree about this shape, and the disagreement is real:
 *
 *   - OpenAI-compatible APIs use a dedicated `tool` role. An assistant message
 *     carries a `tool_calls` array; each result returns as its own message
 *     with a `tool_call_id`.
 *
 *   - Anthropic has no tool role. Assistant content is an ordered array of
 *     blocks (`text`, `tool_use`), and results come back inside a *user* turn
 *     as `tool_result` blocks.
 *
 * The block model is strictly more expressive: it can represent "said
 * something, called a tool, said more" as ordered content within one turn.
 * This flat shape cannot -- it has text and a tool-call list side by side,
 * with no ordering between them.
 *
 * We take the flat shape because it is easier to read and matches our first
 * adapter natively. It breaks when a model interleaves reasoning with tool
 * calls, which is exactly what extended-thinking models do. Milestone C
 * revisits this; expect it to become a block array.
 */
export type ModelMessage =
  | { role: "system"; content: string }
  | { role: "user"; content: string }
  | { role: "assistant"; content: string; toolCalls?: ModelToolCall[] }
  | {
      role: "tool";
      /** Correlates with the ModelToolCall that produced it. */
      toolCallId: string;
      content: string;
      /** Adapters that lack an error channel prefix the text instead. */
      ok: boolean;
    };

// ---------------------------------------------------------------------------
// Request and response
// ---------------------------------------------------------------------------

export interface ModelRequest {
  messages: ModelMessage[];
  /** Registry output. The adapter reshapes this into its vendor's format. */
  tools: ToolSchema[];
  model: string;
  maxTokens?: number;
  temperature?: number;
  /** Cancellation, threaded from the runtime down to the HTTP call. */
  signal?: AbortSignal;
}

/**
 * Why the model stopped generating.
 *
 * Distinct from the runtime's StopReason in events.ts: this describes one API
 * response, that describes an entire run. Conflating them is a common mistake
 * -- "the model emitted tool calls" is not "the agent finished".
 */
export type ModelStopReason =
  | "stop"           // natural end -- with no tool calls, the run is done
  | "tool_calls"     // wants tools executed and to be called again
  | "max_tokens"     // hit the output cap mid-sentence; the reply is truncated
  | "content_filter"
  | "error";

export interface ModelUsage {
  inputTokens: number;
  outputTokens: number;
  /** Prompt-cache hits, where the provider reports them. Absent is not zero. */
  cachedInputTokens?: number;
}

export interface ModelResponse {
  text: string;
  toolCalls: ModelToolCall[];
  stopReason: ModelStopReason;
  usage?: ModelUsage;
  /**
   * The untouched provider payload, kept for --debug only.
   *
   * Nothing in the runtime may read this. The moment a code path branches on
   * `raw`, provider-specific logic has escaped the adapter -- which is the one
   * thing section 3.1 forbids.
   */
  raw?: unknown;
}

// ---------------------------------------------------------------------------
// Capabilities
// ---------------------------------------------------------------------------

export interface ProviderCapabilities {
  toolCalling: boolean;
  streaming: boolean;
  reasoning: boolean;
  vision: boolean;
  maxContextTokens?: number;
}

// ---------------------------------------------------------------------------
// The interface
// ---------------------------------------------------------------------------

export interface LLMProvider {
  /** Stable identifier, e.g. "fake" or "openai-compatible". */
  readonly id: string;

  generate(request: ModelRequest): Promise<ModelResponse>;

  /**
   * Optional until Milestone C. Structural typing means a provider simply
   * omits it, and callers check `if (provider.stream)` -- the same shape as
   * `hasattr` in Python, but verified at compile time.
   */
  stream?(request: ModelRequest): AsyncIterable<ModelStreamEvent>;

  capabilities(): ProviderCapabilities;
}

/** Placeholder shape for Milestone C. Nothing emits these yet. */
export type ModelStreamEvent =
  | { type: "text.delta"; text: string }
  | { type: "tool_call.delta"; id: string; argsChunk: string }
  | { type: "done"; response: ModelResponse };
