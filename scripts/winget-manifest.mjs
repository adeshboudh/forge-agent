#!/usr/bin/env node
// Write the winget manifests for a release. Nothing is submitted anywhere.
//
//   node scripts/winget-manifest.mjs <version> <archives-dir> <out-dir>
//
// winget's catalogue is the repository microsoft/winget-pkgs; a release is added
// by a pull request there that holds three files under
// manifests/a/adeshboudh/forge/<version>/ (version, installer, default locale).
// This writes those three. Opening the pull request is a person's step.
//
// The installer is the zip release.yml attaches, declared as a portable app
// inside a zip, with `forge` as the command alias.
//
// UNVERIFIED: I wrote the field names from memory of the 1.6.0 manifest schema
// and did not run `winget validate` (it needs Windows). Run it before
// submitting; the pull request's checks will run it anyway.
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const REPO = "adeshboudh/forge-agent";
const ID = "adeshboudh.forge";
const SCHEMA = "1.6.0";
const ARCHES = [
  { arch: "x64", archive: "forge-x86_64-pc-windows-msvc.zip" },
  { arch: "arm64", archive: "forge-aarch64-pc-windows-msvc.zip" },
];

export function validVersion(v) {
  return /^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/.test(v);
}

function sum(dir, archive) {
  const file = join(dir, `${archive}.sha256`);
  if (!existsSync(file)) throw new Error(`missing ${file}`);
  const hash = readFileSync(file, "utf8").trim().split(/\s+/)[0].toUpperCase();
  if (!/^[0-9A-F]{64}$/.test(hash)) throw new Error(`${file} does not hold a sha256`);
  return hash; // winget writes it in upper case
}

export function manifests(version, dir) {
  if (!validVersion(version)) throw new Error(`not a version like 1.2.3: ${version}`);
  const head = (type, schema) =>
    `# yaml-language-server: $schema=https://aka.ms/winget-manifest.${schema}.${SCHEMA}.schema.json\n\n` +
    `PackageIdentifier: ${ID}\nPackageVersion: ${version}\n`;
  const installers = ARCHES.map(
    (a) =>
      `- Architecture: ${a.arch}\n` +
      `  InstallerUrl: https://github.com/${REPO}/releases/download/v${version}/${a.archive}\n` +
      `  InstallerSha256: ${sum(dir, a.archive)}\n`,
  ).join("");
  return {
    [`${ID}.yaml`]:
      head("version", "version") +
      `DefaultLocale: en-US\nManifestType: version\nManifestVersion: ${SCHEMA}\n`,
    [`${ID}.installer.yaml`]:
      head("installer", "installer") +
      `InstallerType: zip\nNestedInstallerType: portable\nNestedInstallerFiles:\n` +
      `- RelativeFilePath: forge.exe\n  PortableCommandAlias: forge\n` +
      `Installers:\n${installers}ManifestType: installer\nManifestVersion: ${SCHEMA}\n`,
    [`${ID}.locale.en-US.yaml`]:
      head("defaultLocale", "defaultLocale") +
      `PackageLocale: en-US\nPublisher: adeshboudh\nPackageName: forge\n` +
      `License: MIT\nShortDescription: Educational reimplementation of a production coding-agent harness\n` +
      `PackageUrl: https://github.com/${REPO}\nManifestType: defaultLocale\nManifestVersion: ${SCHEMA}\n`,
  };
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [version, dir, out] = process.argv.slice(2);
  if (!version || !dir || !out) {
    console.error("usage: node scripts/winget-manifest.mjs <version> <archives-dir> <out-dir>");
    process.exit(2);
  }
  try {
    const files = manifests(version, resolve(dir));
    mkdirSync(resolve(out), { recursive: true });
    for (const [name, text] of Object.entries(files)) {
      writeFileSync(join(resolve(out), name), text);
      console.log(name);
    }
  } catch (error) {
    console.error(`winget-manifest: ${error.message}`);
    process.exit(1);
  }
}
