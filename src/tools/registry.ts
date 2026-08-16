/**
 * The tool registry.
 *
 * Holds tools, hands their schemas to the provider, and looks up
 * implementations by name. ARCHITECTURE.md section 5 draws the line clearly:
 * the registry must not own permission policy. It answers "does this tool
 * exist and what is its shape", never "is the model allowed to run it".
 */

import type { Tool } from "./tool.ts";

/**
 * A tool as described to a model, in provider-neutral form.
 *
 * Adapters translate this into whatever wire shape their API wants (section 7).
 * Nothing provider-specific belongs here -- the moment this grows an
 * OpenAI-shaped `function` wrapper, the abstraction has leaked.
 */
export interface ToolSchema {
  name: string;
  description: string;
  parameters: Record<string, unknown>;
}

export class ToolRegistry {
  readonly #tools = new Map<string, Tool>();

  /**
   * Throws on a duplicate name.
   *
   * This one is deliberately loud, unlike almost every other failure in the
   * harness. A duplicate registration is a programming error at startup, not
   * model input -- section 18 says internal invariants should fail loudly.
   * Silently overwriting would mean the model is told about one `read_file`
   * and a different one executes, which is close to unfixable once shipped.
   */
  register(tool: Tool): void {
    if (this.#tools.has(tool.name)) {
      throw new Error(`Tool "${tool.name}" is already registered`);
    }
    this.#tools.set(tool.name, tool);
  }

  registerAll(tools: readonly Tool[]): void {
    for (const tool of tools) this.register(tool);
  }

  /**
   * Returns undefined for an unknown name rather than throwing.
   *
   * Models hallucinate tool names -- especially small ones, and especially
   * mid-refactor when the prompt still mentions a tool that no longer exists.
   * That is recoverable: the dispatcher turns it into a failed tool result
   * naming the tools that do exist, and the next turn corrects itself.
   */
  get(name: string): Tool | undefined {
    return this.#tools.get(name);
  }

  has(name: string): boolean {
    return this.#tools.has(name);
  }

  /** Registration order, which is the order the model sees them in. */
  list(): Tool[] {
    return [...this.#tools.values()];
  }

  names(): string[] {
    return [...this.#tools.keys()];
  }

  get size(): number {
    return this.#tools.size;
  }

  /** What gets sent to the provider on every request. */
  schemas(): ToolSchema[] {
    return this.list().map((tool) => ({
      name: tool.name,
      description: tool.description,
      parameters: tool.parameters,
    }));
  }
}
