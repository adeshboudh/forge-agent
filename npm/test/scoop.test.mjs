// Run: node --test npm/test
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import { manifest } from "../../scripts/scoop-manifest.mjs";

const X64 = "forge-x86_64-pc-windows-msvc.zip";
const ARM = "forge-aarch64-pc-windows-msvc.zip";

function dir({ skip, bad } = {}) {
  const d = mkdtempSync(join(tmpdir(), "forge-scoop-"));
  for (const [a, h] of [[X64, "a"], [ARM, "b"]]) {
    if (a !== skip) writeFileSync(join(d, `${a}.sha256`), `${bad === a ? "zz" : h.repeat(64)}  ${a}\n`);
  }
  return d;
}

test("each architecture gets its zip and its checksum, and the program is forge.exe", () => {
  const m = manifest("0.4.0", dir());
  assert.equal(m.version, "0.4.0");
  assert.equal(m.bin, "forge.exe");
  assert.equal(m.architecture["64bit"].url, `https://github.com/adeshboudh/forge-agent/releases/download/v0.4.0/${X64}`);
  assert.equal(m.architecture["64bit"].hash, "a".repeat(64));
  assert.equal(m.architecture.arm64.url.endsWith(ARM), true);
  assert.equal(m.architecture.arm64.hash, "b".repeat(64));
});

test("autoupdate points at the same zips with the version left as scoop's variable", () => {
  const m = manifest("0.4.0", dir());
  const a = m.autoupdate.architecture;
  assert.ok(a["64bit"].url.includes("/download/v$version/") && a["64bit"].url.endsWith(X64));
  assert.deepEqual(a.arm64.hash, { url: "$url.sha256" });
  assert.equal(m.checkver, "github");
});

test("a missing or malformed checksum, or a bad version, is refused", () => {
  assert.throws(() => manifest("0.4.0", dir({ skip: ARM })), /missing/);
  assert.throws(() => manifest("0.4.0", dir({ bad: X64 })), /does not hold a sha256/);
  for (const v of ["v0.4.0", "1.2", '1.2.3"}']) assert.throws(() => manifest(v, dir()), /not a version/);
});

test("the command prints JSON and exits 2 with no arguments", () => {
  const script = new URL("../../scripts/scoop-manifest.mjs", import.meta.url).pathname;
  assert.equal(spawnSync("node", [script]).status, 2);
  const r = spawnSync("node", [script, "0.4.0", dir()], { encoding: "utf8" });
  assert.equal(JSON.parse(r.stdout).version, "0.4.0");
});
