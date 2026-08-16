/**
 * The tool contract.
 *
 * Every capability the model can reach -- reading files, searching, running
 * commands -- is a Tool. See ARCHITECTURE.md section 3.4 and 8.1.
 *
 * This file owns exactly one boundary: the point where untrusted model output
 * becomes typed data. Nothing downstream of `defineTool` handles `unknown`.
 */

import { z } from "zod";

import type { ToolResult as ToolResultEvent } from "../agent/events.ts";

// ---------------------------------------------------------------------------
// Risk
// ---------------------------------------------------------------------------

/**
 * How dangerous this tool is, per ARCHITECTURE.md section 10's table.
 *
 * A tool *declares* its risk. It does not *decide* anything: section 5 is
 * explicit that the registry must not own permission policy. The permission
 * layer reads this alongside the permission mode, the parsed arguments, and
 * the working directory, and returns allow/ask/deny.
 *
 * Keeping the declaration and the decision in separate modules is what lets
 * command policy get smarter later without touching a single tool.
 */
export type ToolRisk =
  | "read_only"        // pwd, ls, git status, reading a file
  | "workspace_write"  // edits inside the workspace, formatters, installs
  | "external_effect"  // network upload, git push, deployment
  | "destructive";     // rm -rf, sudo, force push

// ---------------------------------------------------------------------------
// Results
// ---------------------------------------------------------------------------

/**
 * What a tool returns.
 *
 * Deliberately *not* the `tool.result` event from events.ts. A tool does not
 * know its own call id, how long it ran, or whether its output was truncated --
 * the dispatcher measures those and wraps this into the event. Letting tools
 * report their own duration would mean twelve implementations of a clock, and
 * twelve chances to lie about it.
 */
export interface ToolOutcome {
  ok: boolean;
  output?: string;
  error?: string;
  /** Structured extras for the event log. Never shown to the model directly. */
  metadata?: Record<string, unknown>;
}

/** Fails to compile unless T is exactly `true`. */
type Assert<T extends true> = T;

/**
 * Compile-time proof that a ToolOutcome can widen into the tool.result event.
 * If the two ever drift apart, this line fails the build rather than the
 * dispatcher failing at runtime.
 */
type _OutcomeFitsEvent = Assert<
  ToolOutcome extends Pick<ToolResultEvent, "ok" | "output" | "error"> ? true : false
>;

export function ok(output: string, metadata?: Record<string, unknown>): ToolOutcome {
  return { ok: true, output, ...(metadata ? { metadata } : {}) };
}

export function fail(error: string, metadata?: Record<string, unknown>): ToolOutcome {
  return { ok: false, error, ...(metadata ? { metadata } : {}) };
}

// ---------------------------------------------------------------------------
// Execution context
// ---------------------------------------------------------------------------

export interface ToolLimits {
  /** Section 8.3: never hand the model unbounded output. */
  maxOutputBytes: number;
}

export interface ToolContext {
  /** Where the tool runs. May differ from workspaceRoot. */
  cwd: string;
  /** Writes outside this stay denied unless explicitly approved (section 9). */
  workspaceRoot: string;
  /**
   * Cancellation. Node's AbortSignal is roughly Python's asyncio cancellation,
   * except it is cooperative and explicit: long-running tools must check it.
   * Section 6.3 lists user cancellation as a stopping condition, and a loop
   * that cannot interrupt a running `bash` cannot honour it.
   */
  signal: AbortSignal;
  limits: ToolLimits;
  /**
   * Stream partial output as it arrives, surfacing a `tool.output` event.
   * Optional to use -- a tool that returns quickly can simply not call it.
   */
  emitOutput(chunk: string): void;
}

/** Cut output to the limit, marking that we did so. Never silently drop. */
export function truncate(text: string, limits: ToolLimits): { text: string; truncated: boolean } {
  const bytes = Buffer.byteLength(text, "utf8");
  if (bytes <= limits.maxOutputBytes) return { text, truncated: false };

  const kept = Buffer.from(text, "utf8").subarray(0, limits.maxOutputBytes).toString("utf8");
  // The model must be told, or it will reason about the tail as if absent.
  const notice = `\n\n[truncated: ${bytes} bytes exceeded the ${limits.maxOutputBytes} byte limit]`;
  return { text: kept + notice, truncated: true };
}

// ---------------------------------------------------------------------------
// The tool interface
// ---------------------------------------------------------------------------

/**
 * The registry-facing shape. Note `execute` takes `unknown`.
 *
 * The spec sketches `Tool<TArgs>`, which cannot be stored heterogeneously:
 * `Tool<ReadFileArgs>` is not assignable to `Tool<unknown>` because function
 * parameters are contravariant, and TypeScript is right to refuse. Casting the
 * problem away would discard the only guarantee we wanted.
 *
 * So the type is erased at the registry boundary and recovered immediately
 * inside each tool by `defineTool`. Argument types are strong where the logic
 * lives, and `unknown` only at the seam where untrusted data actually arrives.
 */
export interface Tool {
  name: string;
  description: string;
  /** JSON Schema sent to the model. Generated -- never hand-written. */
  parameters: Record<string, unknown>;
  risk: ToolRisk;
  execute(rawArgs: unknown, ctx: ToolContext): Promise<ToolOutcome>;
}

export interface ToolDefinition<S extends z.ZodType> {
  name: string;
  /** Written for the model, not for humans. This is prompt surface. */
  description: string;
  risk: ToolRisk;
  schema: S;
  execute(args: z.infer<S>, ctx: ToolContext): Promise<ToolOutcome>;
}

/**
 * Build a Tool from a Zod schema and a typed handler.
 *
 * Two jobs, both about having one source of truth:
 *
 *  1. Generate the JSON Schema we advertise to the model from the same
 *     declaration that validates its reply. A hand-written schema beside a
 *     validator drifts, and the drift is silent -- the model gets told about a
 *     field nothing checks. (Pydantic's `.model_json_schema()`, same idea.)
 *
 *  2. Parse `unknown` into `z.infer<S>` before the handler runs, so tool
 *     implementations never see raw model output.
 */
export function defineTool<S extends z.ZodType>(def: ToolDefinition<S>): Tool {
  // Generated once at construction: this runs on every model request otherwise.
  const parameters = z.toJSONSchema(def.schema, { io: "input" }) as Record<string, unknown>;

  return {
    name: def.name,
    description: def.description,
    risk: def.risk,
    parameters,

    async execute(rawArgs: unknown, ctx: ToolContext): Promise<ToolOutcome> {
      const parsed = def.schema.safeParse(rawArgs);

      if (!parsed.success) {
        // Deliberately a failed outcome, not a thrown error.
        //
        // Section 18: a tool failure is usually data for the agent. Models
        // routinely emit slightly-wrong arguments, and handing the validation
        // message back lets the next turn correct itself -- the self-correction
        // loop Reflexion describes. Throwing here would abort a run over a
        // typo the model could have fixed on its own.
        const detail = parsed.error.issues
          .map((i) => `${i.path.join(".") || "(root)"}: ${i.message}`)
          .join("; ");
        return fail(`Invalid arguments for ${def.name}: ${detail}`, { validation: true });
      }

      return def.execute(parsed.data, ctx);
    },
  };
}
