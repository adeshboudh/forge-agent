#!/usr/bin/env node
// Write the AUR PKGBUILD for a release. Nothing is pushed anywhere.
//
//   node scripts/aur-pkgbuild.mjs <version> <archives-dir> > PKGBUILD
//
// For the package forge-agent-bin on the Arch User Repository (the "-bin"
// suffix is the AUR's convention for "installs a prebuilt binary"). It reads
// the Linux glibc archives release.yml attaches, with their sha256 from the
// .sha256 files. Whoever owns the AUR package pushes it (git over ssh to
// aur.archlinux.org) and runs `makepkg --printsrcinfo > .SRCINFO` beside it.
import { existsSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const REPO = "adeshboudh/forge-agent";
const ARCHES = [
  { arch: "x86_64", archive: "forge-x86_64-unknown-linux-gnu.tar.gz" },
  { arch: "aarch64", archive: "forge-aarch64-unknown-linux-gnu.tar.gz" },
];

export function validVersion(v) {
  // pkgver may not contain "-" in PKGBUILD, so a pre-release tag is refused.
  return /^\d+\.\d+\.\d+$/.test(v);
}

function sum(dir, archive) {
  const file = join(dir, `${archive}.sha256`);
  if (!existsSync(file)) throw new Error(`missing ${file}`);
  const hash = readFileSync(file, "utf8").trim().split(/\s+/)[0].toLowerCase();
  if (!/^[0-9a-f]{64}$/.test(hash)) throw new Error(`${file} does not hold a sha256`);
  return hash;
}

export function pkgbuild(version, dir) {
  if (!validVersion(version)) throw new Error(`not a version like 1.2.3 (no pre-release): ${version}`);
  const sources = ARCHES.map(
    (a) =>
      `source_${a.arch}=("forge-\${pkgver}-${a.arch}.tar.gz::https://github.com/${REPO}/releases/download/v\${pkgver}/${a.archive}")\n` +
      `sha256sums_${a.arch}=('${sum(dir, a.archive)}')\n`,
  ).join("");
  return `# Maintainer: adeshboudh
pkgname=forge-agent-bin
pkgver=${version}
pkgrel=1
pkgdesc='Educational reimplementation of a production coding-agent harness (prebuilt binary)'
arch=('x86_64' 'aarch64')
url='https://github.com/${REPO}'
license=('MIT')
provides=('forge')
conflicts=('forge')
# Prebuilt: nothing to split a debug package from.
options=('!debug')
# The archive holds one file, forge, and is unpacked by makepkg into $srcdir.
${sources}
package() {
  install -Dm755 "$srcdir/forge" "$pkgdir/usr/bin/forge"
}
`;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [version, dir] = process.argv.slice(2);
  if (!version || !dir) {
    console.error("usage: node scripts/aur-pkgbuild.mjs <version> <archives-dir> > PKGBUILD");
    process.exit(2);
  }
  try {
    process.stdout.write(pkgbuild(version, resolve(dir)));
  } catch (error) {
    console.error(`aur-pkgbuild: ${error.message}`);
    process.exit(1);
  }
}
