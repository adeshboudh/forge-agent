/**
 * read_file -- the first tool that touches the disk.
 *
 * ARCHITECTURE.md section 9: line-aware text with sensible size limits.
 *
 * "Line-aware" is doing real work in that sentence. Returning a raw blob would
 * be simpler, but then the model has no vocabulary for pointing at a specific
 * place in the file, and every later edit has to be expressed as a fragile
 * quoted-substring match. Numbering lines here is what makes edit_file
 * addressable in Milestone B.
 */

import * as fs from "node:fs/promises";
import { z } from "zod";

import { defineTool, ok, fail, truncate } from "./tool.ts";
import type { Tool } from "./tool.ts";
import { resolveInWorkspace } from "../security/paths.ts";

/** Default line window. Large enough for most source files, bounded on purpose. */
const DEFAULT_LIMIT = 500;

const schema = z.object({
  path: z
    .string()
    .describe("File path, relative to the workspace root."),
  offset: z
    .number()
    .int()
    .min(1)
    .optional()
    .describe("1-based line number to start reading from. Defaults to the first line."),
  limit: z
    .number()
    .int()
    .min(1)
    .max(5000)
    .optional()
    .describe(`Maximum number of lines to return. Defaults to ${DEFAULT_LIMIT}.`),
});

/**
 * Heuristic binary check: a NUL byte in the first 8 KiB.
 *
 * Same rule git uses. Not exhaustive -- UTF-16 text trips it, some binaries
 * slip past -- but the failure mode we care about is dumping a megabyte of
 * mojibake into the context window, and this catches essentially all of that.
 */
function looksBinary(buffer: Buffer): boolean {
  return buffer.subarray(0, 8192).includes(0);
}

/** `cat -n` style. Width-aligned so the file content stays visually flush. */
function numberLines(lines: string[], startLine: number): string {
  const widest = String(startLine + lines.length - 1).length;
  return lines
    .map((line, i) => `${String(startLine + i).padStart(widest, " ")}\t${line}`)
    .join("\n");
}

export const readFileTool: Tool = defineTool({
  name: "read_file",
  // This description is prompt surface -- the model chooses tools from it.
  // Say what it does and what the arguments mean, not how it is implemented.
  description:
    "Read a text file from the workspace. Returns the contents with 1-based " +
    "line numbers. Use offset and limit to page through large files.",
  risk: "read_only",
  schema,

  async execute(args, ctx) {
    const checked = await resolveInWorkspace(args.path, ctx.workspaceRoot);
    if (!checked.ok) {
      return fail(checked.reason);
    }

    let stat;
    try {
      stat = await fs.stat(checked.absolute);
    } catch (error) {
      const code = (error as NodeJS.ErrnoException).code;
      if (code === "ENOENT") return fail(`File not found: ${args.path}`);
      if (code === "EACCES") return fail(`Permission denied: ${args.path}`);
      throw error; // genuinely unexpected -- let it surface
    }

    if (stat.isDirectory()) {
      // Naming the alternative matters: a bare "is a directory" leaves the
      // model to guess, and it will often guess `bash("ls")` instead.
      return fail(`${args.path} is a directory. Use list_directory instead.`);
    }
    if (!stat.isFile()) {
      return fail(`${args.path} is not a regular file.`);
    }

    const raw = await fs.readFile(checked.absolute);
    if (looksBinary(raw)) {
      return fail(`${args.path} appears to be a binary file (${stat.size} bytes).`);
    }

    const content = raw.toString("utf8");

    // A trailing newline would otherwise produce a phantom final empty line,
    // and the model would cheerfully cite it.
    const allLines = content.split("\n");
    if (allLines.at(-1) === "") allLines.pop();

    const start = args.offset ?? 1;
    const limit = args.limit ?? DEFAULT_LIMIT;

    if (start > allLines.length && allLines.length > 0) {
      return fail(
        `offset ${start} is past the end of ${args.path} (${allLines.length} lines).`,
      );
    }

    const selected = allLines.slice(start - 1, start - 1 + limit);
    const lastLine = start + selected.length - 1;
    const more = lastLine < allLines.length;

    const body = selected.length > 0 ? numberLines(selected, start) : "(empty file)";

    // Byte-level truncation on top of the line window: a single minified line
    // can be megabytes, so the line count alone does not bound the output.
    const cut = truncate(body, ctx.limits);

    // The model must know the view is partial, or it will reason about the
    // file as if it had seen all of it.
    const footer = more
      ? `\n\n[showing lines ${start}-${lastLine} of ${allLines.length}; ` +
        `read again with offset ${lastLine + 1} for more]`
      : "";

    return ok(cut.text + footer, {
      path: checked.relative,
      totalLines: allLines.length,
      shownLines: selected.length,
      truncated: cut.truncated,
    });
  },
});
