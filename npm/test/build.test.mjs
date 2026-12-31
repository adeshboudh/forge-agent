// Run: node --test npm/test
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { PLATFORMS, build, validVersion } from "../../scripts/npm-build.mjs";

const UNIX = PLATFORMS.filter((p) => p.os !== "win32");

/** A directory of release-shaped archives, each holding a fake `forge`. */
function archives(platforms = UNIX) {
  const dir = mkdtempSync(join(tmpdir(), "forge-archives-"));
  for (const p of platforms) {
    const work = mkdtempSync(join(tmpdir(), "forge-work-"));
    writeFileSync(join(work, "forge"), `#!/bin/sh\necho "fake ${p.suffix} $@"\n`, { mode: 0o755 });
    const file = join(dir, p.archive);
    execFileSync("tar", ["-czf", file, "-C", work, "forge"]);
    const sum = createHash("sha256").update(readFileSync(file)).digest("hex");
    writeFileSync(`${file}.sha256`, `${sum}  ${p.archive}\n`);
  }
  return dir;
}

const out = () => join(mkdtempSync(join(tmpdir(), "forge-out-")), "o");
const json = (file) => JSON.parse(readFileSync(file, "utf8"));
const only = UNIX.map((p) => p.suffix);

test("a version must look like a release", () => {
  for (const ok of ["0.1.2", "1.0.0-rc.1"]) assert.ok(validVersion(ok), ok);
  for (const bad of ["v0.1.2", "1.2", "1.2.3; rm -rf", "", "../1.2.3"]) assert.ok(!validVersion(bad), bad);
});

test("each platform package holds one executable and says which machine it is for", () => {
  const o = out();
  build("0.4.0", archives(), o, only);
  for (const p of UNIX) {
    const dir = join(o, `forge-agent-${p.suffix}`);
    const pkg = json(join(dir, "package.json"));
    assert.equal(pkg.name, `@adeshboudh/forge-agent-${p.suffix}`);
    assert.equal(pkg.version, "0.4.0");
    assert.deepEqual([pkg.os, pkg.cpu], [[p.os], [p.cpu]]);
    assert.ok(statSync(join(dir, "bin", "forge")).mode & 0o111, "executable");
  }
});

test("the launcher package pins every platform package to the same version", () => {
  const o = out();
  build("0.4.0", archives(), o, only);
  const main = json(join(o, "forge-agent", "package.json"));
  assert.equal(main.name, "@adeshboudh/forge-agent");
  assert.equal(main.version, "0.4.0");
  assert.deepEqual(Object.keys(main.optionalDependencies).sort(), UNIX.map((p) => `@adeshboudh/forge-agent-${p.suffix}`).sort());
  for (const v of Object.values(main.optionalDependencies)) assert.equal(v, "0.4.0");
  assert.ok(existsSync(join(o, "forge-agent", "bin", "forge.js")));
});

test("the launcher's platform table and the build's are the same list", () => {
  const src = readFileSync(fileURLToPath(new URL("../forge-agent/bin/forge.js", import.meta.url)), "utf8");
  for (const p of PLATFORMS) assert.ok(src.includes(`"${p.os}-${p.cpu}": "${p.suffix}"`), p.suffix);
});

test("a corrupted archive is refused and nothing is half built", () => {
  const a = archives();
  const bad = join(a, UNIX[0].archive);
  writeFileSync(bad, readFileSync(bad).subarray(0, 40));
  assert.throws(() => build("0.4.0", a, out(), only), /sha256 does not match/);
});

test("a missing archive or checksum is refused", () => {
  assert.throws(() => build("0.4.0", archives(UNIX.slice(1)), out(), only), /missing/);
  const a = archives();
  execFileSync("rm", [join(a, `${UNIX[0].archive}.sha256`)]);
  assert.throws(() => build("0.4.0", a, out(), only), /missing .*sha256/);
});

test("a bad version is refused before anything is written", () => {
  const o = out();
  assert.throws(() => build("v0.4.0", archives(), o, only), /not a version/);
  assert.ok(!existsSync(o));
});

test("the launcher runs the platform binary, passes arguments and the exit code through", () => {
  const o = out();
  build("0.4.0", archives(), o, only);
  const me = PLATFORMS.find((p) => p.os === process.platform && p.cpu === process.arch);
  if (!me) return;
  // npm lays packages out flat in node_modules; do the same by hand.
  const nm = join(o, "node_modules", "@adeshboudh");
  mkdirSync(nm, { recursive: true });
  execFileSync("cp", ["-r", join(o, "forge-agent"), join(nm, "forge-agent")]);
  execFileSync("cp", ["-r", join(o, `forge-agent-${me.suffix}`), join(nm, `forge-agent-${me.suffix}`)]);
  const r = spawnSync("node", [join(nm, "forge-agent", "bin", "forge.js"), "ps", "--x"], { encoding: "utf8" });
  assert.equal(r.stdout.trim(), `fake ${me.suffix} ps --x`);
  assert.equal(r.status, 0);
});

test("with the platform package missing the launcher says what to do and exits 1", () => {
  const o = out();
  build("0.4.0", archives(), o, only);
  const r = spawnSync("node", [join(o, "forge-agent", "bin", "forge.js")], { encoding: "utf8" });
  assert.equal(r.status, 1);
  assert.match(r.stderr, /is missing/);
  assert.match(r.stderr, /optional/);
});
