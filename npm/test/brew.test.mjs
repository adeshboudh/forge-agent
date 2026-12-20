// Run: node --test npm/test
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import { formula, validVersion } from "../../scripts/brew-formula.mjs";

const ARCHIVES = [
  "forge-aarch64-apple-darwin.tar.gz",
  "forge-x86_64-apple-darwin.tar.gz",
  "forge-aarch64-unknown-linux-gnu.tar.gz",
  "forge-x86_64-unknown-linux-gnu.tar.gz",
];
const hash = (i) => String(i + 1).repeat(64).slice(0, 64).replace(/[^0-9a-f]/g, "a");

function dir(skip) {
  const d = mkdtempSync(join(tmpdir(), "forge-brew-"));
  ARCHIVES.forEach((a, i) => {
    if (a !== skip) writeFileSync(join(d, `${a}.sha256`), `${hash(i)}  ${a}\n`);
  });
  return d;
}

test("each platform gets its own archive address and its own checksum", () => {
  const f = formula("0.4.0", dir());
  ARCHIVES.forEach((a, i) => {
    assert.ok(f.includes(`releases/download/v0.4.0/${a}"`), a);
    assert.ok(f.includes(`sha256 "${hash(i)}"`), a);
  });
  // macOS blocks come before Linux ones, arm before intel: the order in the file is the order here.
  assert.ok(f.indexOf("on_macos") < f.indexOf("on_linux"));
  assert.ok(f.includes('version "0.4.0"') && f.includes('bin.install "forge"'));
});

test("the class and the install target match what brew and the archive expect", () => {
  const f = formula("0.4.0", dir());
  assert.match(f, /^class ForgeAgent < Formula$/m);
  assert.match(f, /shell_output\("#\{bin\}\/forge --version"\)/);
});

test("a missing or malformed checksum, or a bad version, is refused", () => {
  assert.throws(() => formula("0.4.0", dir(ARCHIVES[2])), /missing/);
  const bad = dir();
  writeFileSync(join(bad, `${ARCHIVES[0]}.sha256`), "nothex  x\n");
  assert.throws(() => formula("0.4.0", bad), /does not hold a sha256/);
  for (const v of ["v0.4.0", "1.2", 'a"; system "x']) assert.ok(!validVersion(v), v);
  assert.throws(() => formula('0.4.0"; system "x', dir()), /not a version/);
});

test("the output is valid Ruby", () => {
  const d = mkdtempSync(join(tmpdir(), "forge-rb-"));
  const file = join(d, "forge-agent.rb");
  writeFileSync(file, formula("0.4.0", dir()));
  const r = spawnSync("ruby", ["-c", file], { encoding: "utf8" });
  if (r.error) return; // no ruby here; the other tests still ran
  assert.equal(r.status, 0, r.stderr);
});

test("the command prints the formula and exits 2 with no arguments", () => {
  const script = new URL("../../scripts/brew-formula.mjs", import.meta.url).pathname;
  assert.equal(spawnSync("node", [script]).status, 2);
  const out = execFileSync("node", [script, "0.4.0", dir()], { encoding: "utf8" });
  assert.match(out, /class ForgeAgent/);
});
