import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";

import { resolveInWorkspace, isInside } from "../../src/security/paths.ts";

let root: string;
let outside: string;

before(async () => {
  const base = await fs.realpath(await fs.mkdtemp(path.join(os.tmpdir(), "forge-paths-")));
  root = path.join(base, "workspace");
  outside = path.join(base, "outside");

  await fs.mkdir(path.join(root, "src"), { recursive: true });
  await fs.mkdir(outside, { recursive: true });
  await fs.writeFile(path.join(root, "src", "app.ts"), "inside\n");
  await fs.writeFile(path.join(outside, "secrets.txt"), "stolen\n");

  // A sibling directory whose name shares the workspace prefix. This is the
  // case a `startsWith` check gets wrong.
  await fs.mkdir(`${root}-evil`, { recursive: true });
  await fs.writeFile(path.join(`${root}-evil`, "loot.txt"), "loot\n");
});

after(async () => {
  await fs.rm(path.dirname(root), { recursive: true, force: true });
});

test("accepts paths inside the workspace", async () => {
  const result = await resolveInWorkspace("src/app.ts", root);
  assert.equal(result.ok, true);
  assert.equal(result.ok && result.relative, path.join("src", "app.ts"));
});

test("accepts the workspace root itself", async () => {
  const result = await resolveInWorkspace(".", root);
  assert.equal(result.ok, true);
  assert.equal(result.ok && result.relative, ".");
});

test("rejects traversal with ..", async () => {
  const result = await resolveInWorkspace("../outside/secrets.txt", root);
  assert.equal(result.ok, false);
  assert.match(result.ok === false ? result.reason : "", /escapes the workspace/);
});

test("rejects traversal buried mid-path", async () => {
  const result = await resolveInWorkspace("src/../../outside/secrets.txt", root);
  assert.equal(result.ok, false);
});

test("rejects absolute paths outside the workspace", async () => {
  const result = await resolveInWorkspace("/etc/passwd", root);
  assert.equal(result.ok, false);
});

test("rejects a sibling directory sharing the workspace prefix", async () => {
  // The regression test for `target.startsWith(root)`: "/tmp/x/workspace-evil"
  // begins with "/tmp/x/workspace", so a prefix check would allow this.
  const result = await resolveInWorkspace(`${root}-evil/loot.txt`, root);
  assert.equal(result.ok, false, "prefix matching must not be used for containment");
});

test("rejects a symlink that points outside the workspace", async () => {
  // Contains no "..", is not absolute, and lives inside the workspace. Every
  // string-level check passes. Only resolving the physical path catches it.
  const link = path.join(root, "escape-hatch");
  await fs.symlink(outside, link, "dir");

  const result = await resolveInWorkspace("escape-hatch/secrets.txt", root);
  assert.equal(result.ok, false, "containment must be checked after realpath");
});

test("rejects a symlinked file pointing outside the workspace", async () => {
  const link = path.join(root, "passwd-link");
  await fs.symlink(path.join(outside, "secrets.txt"), link, "file");

  const result = await resolveInWorkspace("passwd-link", root);
  assert.equal(result.ok, false);
});

test("allows a symlink that stays inside the workspace", async () => {
  const link = path.join(root, "app-link");
  await fs.symlink(path.join(root, "src", "app.ts"), link, "file");

  const result = await resolveInWorkspace("app-link", root);
  assert.equal(result.ok, true);
  assert.equal(result.ok && result.relative, path.join("src", "app.ts"));
});

test("allows paths that do not exist yet, for future writes", async () => {
  const result = await resolveInWorkspace("src/new-file.ts", root);
  assert.equal(result.ok, true);
});

test("rejects a not-yet-existing path under a symlinked parent", async () => {
  const link = path.join(root, "out-link");
  await fs.symlink(outside, link, "dir");

  const result = await resolveInWorkspace("out-link/planted.txt", root);
  assert.equal(result.ok, false, "missing-path resolution must still resolve real parents");
});

test("rejects null bytes", async () => {
  const result = await resolveInWorkspace("safe.txt\0../../etc/passwd", root);
  assert.equal(result.ok, false);
  assert.match(result.ok === false ? result.reason : "", /null byte/);
});

test("rejects an empty path", async () => {
  const result = await resolveInWorkspace("", root);
  assert.equal(result.ok, false);
});

test("isInside handles boundaries without string prefixing", () => {
  assert.equal(isInside("/repo", "/repo"), true);
  assert.equal(isInside("/repo", "/repo/src/a.ts"), true);
  assert.equal(isInside("/repo", "/repo-evil/loot"), false);
  assert.equal(isInside("/repo", "/repository"), false);
  assert.equal(isInside("/repo", "/etc/passwd"), false);
  assert.equal(isInside("/repo", "/"), false);
});
