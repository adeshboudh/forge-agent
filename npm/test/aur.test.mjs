// Run: node --test npm/test
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import { pkgbuild } from "../../scripts/aur-pkgbuild.mjs";

const X64 = "forge-x86_64-unknown-linux-gnu.tar.gz";
const ARM = "forge-aarch64-unknown-linux-gnu.tar.gz";

function dir(skip) {
  const d = mkdtempSync(join(tmpdir(), "forge-aur-"));
  for (const [a, h] of [[X64, "a"], [ARM, "b"]]) {
    if (a !== skip) writeFileSync(join(d, `${a}.sha256`), `${h.repeat(64)}  ${a}\n`);
  }
  return d;
}

test("each architecture has its own source and checksum", () => {
  const p = pkgbuild("0.4.0", dir());
  assert.match(p, /^pkgver=0\.4\.0$/m);
  assert.match(p, new RegExp(`source_x86_64=\\(".*/v\\$\\{pkgver\\}/${X64}"\\)`));
  assert.match(p, new RegExp(`sha256sums_x86_64=\\('a{64}'\\)`));
  assert.match(p, new RegExp(`sha256sums_aarch64=\\('b{64}'\\)`));
  assert.match(p, /install -Dm755 "\$srcdir\/forge" "\$pkgdir\/usr\/bin\/forge"/);
});

test("a pre-release, a bad version or a missing checksum is refused", () => {
  for (const v of ["1.0.0-rc.1", "v0.4.0", "1.2", "0.4.0'; rm -rf ~; '"]) {
    assert.throws(() => pkgbuild(v, dir()), /not a version/, v);
  }
  assert.throws(() => pkgbuild("0.4.0", dir(ARM)), /missing/);
});

test("the output is valid bash and, where makepkg exists, valid for it", () => {
  const d = mkdtempSync(join(tmpdir(), "forge-aur-out-"));
  writeFileSync(join(d, "PKGBUILD"), pkgbuild("0.4.0", dir()));
  assert.equal(spawnSync("bash", ["-n", join(d, "PKGBUILD")]).status, 0);
  const r = spawnSync("makepkg", ["--printsrcinfo"], { cwd: d, encoding: "utf8" });
  if (r.error) return; // not an Arch machine
  assert.equal(r.status, 0, r.stderr);
  assert.match(r.stdout, /pkgname = forge-agent-bin/);
  assert.match(r.stdout, /source_aarch64 = forge-0\.4\.0-aarch64\.tar\.gz::/);
});
