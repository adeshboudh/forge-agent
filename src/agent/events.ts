/**
 * The event stream.
 *
 * Everything the runtime does becomes an event. The CLI renders events, the
 * session store appends them to JSONL, and tests assert on them. Nothing else
 * in the harness is allowed to print or persist directly -- see ARCHITECTURE.md
 * sections 15 and 16.
 *
 * That makes this file the widest-blast-radius type in the project, so it is
 * worth reading slowly.
 */

// ---------------------------------------------------------------------------
// Envelope
// ---------------------------------------------------------------------------

/**
 * Attached to every event.
 *
 * The spec does not ask for these fields. They exist because two items on the
 * post-v0.1 roadmap read from this log rather than from live state:
 *
 *   - crash durability (roadmap #2) needs `seq` to answer "what had already
 *     happened before the process died?" without replaying side effects
 *   - tracing and cost accounting (roadmap #4) need `ts` and `turn` to answer
 *     "where did the wall-clock time and the tokens actually go?"
 *
 * Both are cheap now and near-impossible to backfill once sessions exist on
 * disk, because old logs would be missing the fields.
 */
export interface EventMeta {
  /** Monotonic within a session, starting at 0. Gaps mean data loss. */
  seq: number;
  /** ISO 8601, wall clock at emit time. */
  ts: string;
  /** Which agent loop iteration produced this. Starts at 0 for pre-loop events. */
  turn: number;
}

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

/**
 * Why the loop stopped.
 *
 * This is ARCHITECTURE.md section 6.3's list of stopping conditions, lifted
 * into the type system. The spec's rule is "never allow an accidental infinite
 * tool loop" -- naming every legal exit makes the runtime unable to end a run
 * without saying which one applied.
 */
export type StopReason =
  | "final_response"    // model returned no tool calls -- the good ending
  | "cancelled"         // user interrupted
  | "max_turns"
  | "max_tool_calls"
  | "budget_exhausted"  // token, cost, or wall-clock limit
  | "policy_blocked"    // permission layer refused to continue
  | "error";            // unrecoverable provider or harness failure

export interface RunStart {
  type: "run.start";
  input: string;
  cwd: string;
  /** Recorded per-run, not per-session: the model may change mid-session. */
  provider: string;
  model: string;
}

export interface RunEnd {
  type: "run.end";
  reason: StopReason;
}

// ---------------------------------------------------------------------------
// Conversation
// ---------------------------------------------------------------------------

export interface UserMessage {
  type: "user.message";
  text: string;
}

/** One streamed chunk of assistant text. Transient -- see DurableEvent below. */
export interface AssistantDelta {
  type: "assistant.delta";
  text: string;
}

/** A complete assistant message, assembled from its deltas. */
export interface AssistantMessage {
  type: "assistant.message";
  text: string;
  /** True when this message ended the run rather than requesting tools. */
  final: boolean;
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

/**
 * The model has *requested* a tool. Nothing has run yet.
 *
 * The naming matters. ARCHITECTURE.md section 3.3: the model proposes, the
 * harness disposes. An event named `tool.start` would imply execution began at
 * the moment the model asked, which is exactly the confusion the permission
 * layer exists to prevent.
 */
export interface ToolCall {
  type: "tool.call";
  /** Correlates with the matching ToolResult. Provider-supplied where available. */
  id: string;
  tool: string;
  /** Unvalidated. This came from the model; treat it as untrusted input. */
  args: unknown;
}

/** One chunk of streaming tool output, e.g. a long-running test command. */
export interface ToolOutputDelta {
  type: "tool.output";
  id: string;
  chunk: string;
}

export interface ToolResult {
  type: "tool.result";
  id: string;
  ok: boolean;
  output?: string;
  error?: string;
  durationMs: number;
  /** True when output hit the size limit from section 8.3 and was cut. */
  truncated: boolean;
}

// ---------------------------------------------------------------------------
// Permission
// ---------------------------------------------------------------------------

export interface ApprovalRequired {
  type: "approval.required";
  /** Matches the ToolCall id awaiting this decision. */
  id: string;
  tool: string;
  args: unknown;
  reason: string;
}

export interface ApprovalDecision {
  type: "approval.decision";
  id: string;
  decision: "allow" | "deny";
  /** True when the user chose "always allow" and policy was widened. */
  remembered: boolean;
}

// ---------------------------------------------------------------------------
// Accounting
// ---------------------------------------------------------------------------

export interface Usage {
  type: "usage";
  inputTokens: number;
  outputTokens: number;
  /** Absent when the provider does not report enough to compute it. */
  costUsd?: number;
}

/**
 * Categories from ARCHITECTURE.md section 18.
 *
 * `recoverable` on ErrorEvent is the load-bearing distinction: a failing test
 * command is *data for the model*, not a crash. Losing that distinction is how
 * harnesses end up aborting runs that the agent could have recovered from.
 */
export type ErrorCategory =
  | "provider_auth"
  | "provider_transient"
  | "malformed_tool_call"
  | "validation"
  | "permission_denied"
  | "tool_execution"
  | "filesystem"
  | "cancelled"
  | "internal";

export interface ErrorEvent {
  type: "error";
  message: string;
  category: ErrorCategory;
  /** False means the run must stop. True means feed it back to the model. */
  recoverable: boolean;
}

// ---------------------------------------------------------------------------
// The union
// ---------------------------------------------------------------------------

/** Every event payload, before the envelope is attached. */
export type EventPayload =
  | RunStart
  | RunEnd
  | UserMessage
  | AssistantDelta
  | AssistantMessage
  | ToolCall
  | ToolOutputDelta
  | ToolResult
  | ApprovalRequired
  | ApprovalDecision
  | Usage
  | ErrorEvent;

/** What the runtime emits and the CLI renders. */
export type AgentEvent = EventPayload & EventMeta;

/**
 * Events that exist only for live rendering and are never persisted.
 *
 * Streaming deltas are the reason the spec's two event lists (sections 12 and
 * 15) disagree. One `assistant.delta` per token would mean tens of thousands
 * of JSONL lines to reconstruct a handful of messages, so we persist the
 * assembled `assistant.message` and drop the deltas that built it.
 */
export type TransientEventType = AssistantDelta["type"] | ToolOutputDelta["type"];

/**
 * What actually lands in the session log.
 *
 * Derived by subtraction rather than written out by hand, so adding a new event
 * to EventPayload automatically makes it durable. The failure mode we are
 * designing against is a second hand-maintained list that silently drifts --
 * an event that renders correctly but never survives a restart.
 */
export type DurableEvent = Exclude<EventPayload, { type: TransientEventType }> & EventMeta;

const TRANSIENT_TYPES = new Set<string>(
  ["assistant.delta", "tool.output"] satisfies TransientEventType[],
);

/**
 * Type guard used by the session store to decide what to append.
 *
 * `satisfies` above makes the runtime Set and the compile-time union verify
 * against each other: a typo in the string literal fails typecheck, and a new
 * transient type added to the union without updating the Set fails too.
 */
export function isDurable(event: AgentEvent): event is DurableEvent {
  return !TRANSIENT_TYPES.has(event.type);
}

// ---------------------------------------------------------------------------
// Exhaustiveness
// ---------------------------------------------------------------------------

/**
 * Call in the default branch of any switch over `AgentEvent["type"]`.
 *
 * If every case is handled, TypeScript narrows the argument to `never` and this
 * compiles. If a case is missing -- including one added to the union months
 * from now -- the argument is not `never` and the build fails, naming the
 * unhandled event. That turns "did I update the CLI renderer?" from a code
 * review question into a compiler error.
 */
export function assertNever(value: never): never {
  throw new Error(`Unhandled event variant: ${JSON.stringify(value)}`);
}
