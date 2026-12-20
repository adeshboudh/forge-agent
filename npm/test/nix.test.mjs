// Run: node --test npm/test
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import { expression, sri } from "../../scripts/nix-expr.mjs";

const ARCHIVES = [
  "forge-x86_64-unknown-linux-gnu.tar.gz",
  "forge-aarch64-unknown-linux-gnu.tar.gz",
  "forge-x86_64-apple-darwin.tar.gz",
  "forge-aarch64-apple-darwin.tar.gz",
];
const digest = (i) => createHash("sha256").update(`archive ${i}`).digest();

function dir(skip) {
  const d = mkdtempSync(join(tmpdir(), "forge-nix-"));
  ARCHIVES.forEach((a, i) => {
    if (a !== skip) writeFileSync(join(d, `${a}.sha256`), `${digest(i).toString("hex")}  ${a}\n`);
  });
  return d;
}

test("a hex checksum becomes the base64 form Nix reads", () => {
  assert.equal(sri(dir(), ARCHIVES[0]), `sha256-${digest(0).toString("base64")}`);
});

test("every system has its archive and its own hash", () => {
  const e = expression("0.4.0", dir());
  ARCHIVES.forEach((a, i) => {
    assert.ok(e.includes(`/${a}";`), a);
    assert.ok(e.includes(`hash = "sha256-${digest(i).toString("base64")}";`), a);
  });
  for (const system of ["x86_64-linux", "aarch64-linux", "x86_64-darwin", "aarch64-darwin"]) {
    assert.ok(e.includes(`    ${system} = {`), system);
  }
  assert.ok(e.includes('version = "0.4.0";'));
  assert.ok(e.includes("install -Dm755 forge $out/bin/forge"));
});

test("a bad version or a missing checksum is refused, and the URL keeps Nix's own variable", () => {
  assert.throws(() => expression('0.4.0"; evil', dir()), /not a version/);
  assert.throws(() => expression("0.4.0", dir(ARCHIVES[1])), /missing/);
  assert.ok(expression("0.4.0", dir()).includes("/download/v${version}/"));
});

test("where nix-instantiate exists the expression parses", () => {
  const d = mkdtempSync(join(tmpdir(), "forge-nix-out-"));
  writeFileSync(join(d, "forge-agent.nix"), expression("0.4.0", dir()));
  const r = spawnSync("nix-instantiate", ["--parse", join(d, "forge-agent.nix")], { encoding: "utf8" });
  if (r.error) return; // no Nix here
  assert.equal(r.status, 0, r.stderr);
});
