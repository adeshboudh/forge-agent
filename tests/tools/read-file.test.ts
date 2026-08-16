import { test, before, after } from "node:test";
import assert from "node:assert/strict";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";

import { readFileTool } from "../../src/tools/read-file.ts";
import type { ToolContext } from "../../src/tools/tool.ts";

let root: string;

function ctx(maxOutputBytes = 20_000): ToolContext {
  return {
    cwd: root,
    workspaceRoot: root,
    signal: new AbortController().signal,
    limits: { maxOutputBytes },
    emitOutput: () => {},
  };
}

before(async () => {
  root = await fs.realpath(await fs.mkdtemp(path.join(os.tmpdir(), "forge-readfile-")));
  await fs.mkdir(path.join(root, "src"), { recursive: true });

  await fs.writeFile(path.join(root, "src", "app.ts"), "one\ntwo\nthree\n");
  await fs.writeFile(path.join(root, "empty.txt"), "");
  await fs.writeFile(path.join(root, "no-trailing.txt"), "a\nb");
  await fs.writeFile(path.join(root, "binary.bin"), Buffer.from([0x89, 0x50, 0x00, 0x01, 0x02]));
  await fs.writeFile(
    path.join(root, "long.txt"),
    Array.from({ length: 1200 }, (_, i) => `line ${i + 1}`).join("\n") + "\n",
  );
});

after(async () => {
  await fs.rm(root, { recursive: true, force: true });
});

test("reads a file with 1-based line numbers", async () => {
  const result = await readFileTool.execute({ path: "src/app.ts" }, ctx());

  assert.equal(result.ok, true);
  assert.equal(result.output, "1\tone\n2\ttwo\n3\tthree");
  assert.equal(result.metadata?.totalLines, 3);
});

test("a trailing newline does not create a phantom last line", async () => {
  // "one\ntwo\nthree\n".split("\n") yields a 4th empty element. If we kept it,
  // the model would see line 4 and could cite it in an edit.
  const withNewline = await readFileTool.execute({ path: "src/app.ts" }, ctx());
  const without = await readFileTool.execute({ path: "no-trailing.txt" }, ctx());

  assert.equal(withNewline.metadata?.totalLines, 3);
  assert.equal(without.metadata?.totalLines, 2);
  assert.equal(without.output, "1\ta\n2\tb");
});

test("offset and limit page through a file", async () => {
  const result = await readFileTool.execute({ path: "src/app.ts", offset: 2, limit: 1 }, ctx());

  assert.match(result.output ?? "", /^2\ttwo/);
  assert.equal(result.metadata?.shownLines, 1);
  // Line 3 was not shown, so the model is told where to resume.
  assert.match(result.output ?? "", /showing lines 2-2 of 3; read again with offset 3/);
});

test("a partial view tells the model how to continue", async () => {
  const result = await readFileTool.execute({ path: "long.txt" }, ctx());

  assert.equal(result.ok, true);
  // Default window is 500 lines of 1200.
  assert.equal(result.metadata?.shownLines, 500);
  assert.match(result.output ?? "", /showing lines 1-500 of 1200/);
  assert.match(result.output ?? "", /offset 501/);
});

test("a complete view carries no continuation footer", async () => {
  const result = await readFileTool.execute({ path: "src/app.ts" }, ctx());
  assert.doesNotMatch(result.output ?? "", /showing lines/);
});

test("byte truncation applies on top of the line window", async () => {
  // One minified line can be megabytes, so a line count alone does not bound
  // the output the model receives.
  const result = await readFileTool.execute({ path: "long.txt" }, ctx(200));

  assert.equal(result.ok, true);
  assert.equal(result.metadata?.truncated, true);
  assert.match(result.output ?? "", /\[truncated: \d+ bytes exceeded the 200 byte limit\]/);
});

test("an empty file reads as empty rather than failing", async () => {
  const result = await readFileTool.execute({ path: "empty.txt" }, ctx());
  assert.equal(result.ok, true);
  assert.equal(result.output, "(empty file)");
});

test("missing files fail as data", async () => {
  const result = await readFileTool.execute({ path: "nope.ts" }, ctx());
  assert.equal(result.ok, false);
  assert.match(result.error ?? "", /File not found/);
});

test("directories fail and name the alternative", async () => {
  const result = await readFileTool.execute({ path: "src" }, ctx());
  assert.equal(result.ok, false);
  // Without the hint the model tends to reach for bash("ls") instead.
  assert.match(result.error ?? "", /list_directory/);
});

test("binary files are refused before reaching the context window", async () => {
  const result = await readFileTool.execute({ path: "binary.bin" }, ctx());
  assert.equal(result.ok, false);
  assert.match(result.error ?? "", /binary/);
});

test("offset past the end is an error, not silence", async () => {
  const result = await readFileTool.execute({ path: "src/app.ts", offset: 99 }, ctx());
  assert.equal(result.ok, false);
  assert.match(result.error ?? "", /past the end/);
});

test("path containment is enforced through the tool", async () => {
  const result = await readFileTool.execute({ path: "../../etc/passwd" }, ctx());
  assert.equal(result.ok, false);
  assert.match(result.error ?? "", /escapes the workspace/);
});

test("invalid arguments never reach the filesystem", async () => {
  const result = await readFileTool.execute({ path: 42 }, ctx());
  assert.equal(result.ok, false);
  assert.match(result.error ?? "", /Invalid arguments for read_file/);
});
