// Run: node --test npm/test
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import { manifests } from "../../scripts/winget-manifest.mjs";

const X64 = "forge-x86_64-pc-windows-msvc.zip";
const ARM = "forge-aarch64-pc-windows-msvc.zip";

function dir(skip) {
  const d = mkdtempSync(join(tmpdir(), "forge-winget-"));
  for (const [a, h] of [[X64, "a"], [ARM, "b"]]) {
    if (a !== skip) writeFileSync(join(d, `${a}.sha256`), `${h.repeat(64)}  ${a}\n`);
  }
  return d;
}

test("three files, each naming the same package and version", () => {
  const m = manifests("0.4.0", dir());
  assert.deepEqual(Object.keys(m).sort(), [
    "adeshboudh.forge.installer.yaml",
    "adeshboudh.forge.locale.en-US.yaml",
    "adeshboudh.forge.yaml",
  ]);
  for (const text of Object.values(m)) {
    assert.match(text, /^PackageIdentifier: adeshboudh\.forge$/m);
    assert.match(text, /^PackageVersion: 0\.4\.0$/m);
    assert.match(text, /^ManifestVersion: 1\.6\.0$/m);
  }
});

test("the installer lists both architectures with upper-case checksums and a forge alias", () => {
  const t = manifests("0.4.0", dir())["adeshboudh.forge.installer.yaml"];
  assert.match(t, new RegExp(`Architecture: x64\\n  InstallerUrl: .*/v0\\.4\\.0/${X64}\\n  InstallerSha256: A{64}\\n`));
  assert.match(t, new RegExp(`Architecture: arm64\\n  InstallerUrl: .*/v0\\.4\\.0/${ARM}\\n  InstallerSha256: B{64}\\n`));
  assert.match(t, /NestedInstallerType: portable/);
  assert.match(t, /PortableCommandAlias: forge/);
});

test("a missing checksum or a bad version is refused", () => {
  assert.throws(() => manifests("0.4.0", dir(ARM)), /missing/);
  assert.throws(() => manifests("0.4.0\nInstallerType: exe", dir()), /not a version/);
});

test("the command writes the three files and exits 2 with no arguments", () => {
  const script = new URL("../../scripts/winget-manifest.mjs", import.meta.url).pathname;
  assert.equal(spawnSync("node", [script]).status, 2);
  const out = join(mkdtempSync(join(tmpdir(), "forge-wg-out-")), "o");
  assert.equal(spawnSync("node", [script, "0.4.0", dir(), out]).status, 0);
  assert.equal(readdirSync(out).length, 3);
});
