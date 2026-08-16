/**
 * Workspace path containment.
 *
 * ARCHITECTURE.md section 9: reads and writes stay inside the active workspace
 * unless explicitly approved. This module is the only place that decides
 * whether a path is inside -- tools call it, they never reimplement it.
 *
 * Every path here originates from the model, so it is hostile input by default.
 * Not because the model is adversarial, but because it will confidently produce
 * `../../../etc/passwd` when a prompt goes sideways, and "the model probably
 * won't" is not a security boundary.
 */

import * as fs from "node:fs/promises";
import * as path from "node:path";

export type PathCheck =
  | { ok: true; absolute: string; relative: string }
  | { ok: false; reason: string };

/**
 * Is `target` at or beneath `root`, both already absolute and real?
 *
 * The tempting version of this function is:
 *
 *     target.startsWith(root)
 *
 * which is wrong, and wrong in a way that reads as correct. `/repo-evil`
 * starts with `/repo`. String prefixes do not respect path boundaries.
 *
 * `path.relative` does. If reaching the target requires stepping up, the
 * result begins with `..`; if the two live on different roots (Windows drives),
 * the result is absolute. Neither is inside.
 */
export function isInside(root: string, target: string): boolean {
  if (target === root) return true;
  const rel = path.relative(root, target);
  return rel !== "" && !rel.startsWith("..") && !path.isAbsolute(rel);
}

/**
 * Resolve a path, following symlinks, tolerating a target that does not exist.
 *
 * `fs.realpath` throws ENOENT on missing paths, but write_file legitimately
 * targets files that are not there yet. So walk up to the nearest existing
 * ancestor, resolve *that* physically, and re-attach the missing tail.
 *
 * Resolving the existing part is the point: a symlinked parent directory must
 * not smuggle a write outside the workspace.
 */
async function realpathAllowingMissing(target: string): Promise<string> {
  let current = target;
  const missing: string[] = [];

  for (;;) {
    try {
      const real = await fs.realpath(current);
      return missing.length > 0 ? path.join(real, ...missing.reverse()) : real;
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;

      const parent = path.dirname(current);
      if (parent === current) return target; // reached the filesystem root
      missing.push(path.basename(current));
      current = parent;
    }
  }
}

/**
 * Resolve a model-supplied path against the workspace, or reject it.
 *
 * Returns a result rather than throwing: a bad path is the model's mistake,
 * and section 18 wants that fed back as data so the next turn can correct it.
 * A thrown exception would end the run over a fixable error.
 *
 * Order matters. Containment is checked *after* symlink resolution, because a
 * symlink inside the workspace pointing at /etc contains no `..` and passes
 * every string-level check that has ever been written.
 */
export async function resolveInWorkspace(
  input: string,
  workspaceRoot: string,
): Promise<PathCheck> {
  if (input.length === 0) {
    return { ok: false, reason: "path is empty" };
  }

  // A NUL truncates the string inside libc, so "safe.txt\0../../etc/passwd"
  // can validate as one path and open as another. Node rejects these itself,
  // but rejecting here keeps the reason legible instead of surfacing an
  // ERR_INVALID_ARG_VALUE from three layers down.
  if (input.includes("\0")) {
    return { ok: false, reason: "path contains a null byte" };
  }

  // Resolve the root physically too, so a symlinked workspace still compares
  // like with like.
  const root = await fs.realpath(path.resolve(workspaceRoot));
  const candidate = path.resolve(root, input);
  const resolved = await realpathAllowingMissing(candidate);

  if (!isInside(root, resolved)) {
    return {
      ok: false,
      reason: `path escapes the workspace: ${input} resolves outside ${root}`,
    };
  }

  return {
    ok: true,
    absolute: resolved,
    relative: path.relative(root, resolved) || ".",
  };
}
