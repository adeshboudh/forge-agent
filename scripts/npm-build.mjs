#!/usr/bin/env node
// Build the npm packages from a release's archives. Nothing here is published.
//
//   node scripts/npm-build.mjs <version> <archives-dir> <out-dir>
//
// <archives-dir> holds what release.yml produces (forge-<target>.tar.gz,
// forge-x86_64-pc-windows-msvc.zip). For each platform this writes
// <out-dir>/forge-agent-<os>-<cpu>/ (the binary plus a package.json whose "os"
// and "cpu" make npm skip it elsewhere) and <out-dir>/forge-agent/ (the
// launcher, with every optionalDependencies version set to <version>).
//
// The packages are named @adeshboudh/forge-agent...: npm refused
// forge-agent-win32-arm64 as spam (2026-12-31), and names inside a person's own
// scope cannot be mistaken for somebody else's. The folders keep the short names.
//
// NAIVE: the archives' .sha256 files are checked, which catches a corrupt
// download, not a compromised release (same limit as scripts/install.sh).
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  chmodSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync,
  readdirSync, rmSync, writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

// Must match TARGETS in npm/forge-agent/bin/forge.js.
export const PLATFORMS = [
  { suffix: "linux-x64", os: "linux", cpu: "x64", archive: "forge-x86_64-unknown-linux-gnu.tar.gz" },
  { suffix: "linux-arm64", os: "linux", cpu: "arm64", archive: "forge-aarch64-unknown-linux-gnu.tar.gz" },
  { suffix: "darwin-x64", os: "darwin", cpu: "x64", archive: "forge-x86_64-apple-darwin.tar.gz" },
  { suffix: "darwin-arm64", os: "darwin", cpu: "arm64", archive: "forge-aarch64-apple-darwin.tar.gz" },
  { suffix: "win32-x64", os: "win32", cpu: "x64", archive: "forge-x86_64-pc-windows-msvc.zip" },
  { suffix: "win32-arm64", os: "win32", cpu: "arm64", archive: "forge-aarch64-pc-windows-msvc.zip" },
];

const SCOPE = "@adeshboudh";
const here = dirname(fileURLToPath(import.meta.url));

export function validVersion(v) {
  return /^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/.test(v);
}

function sha256(file) {
  return createHash("sha256").update(readFileSync(file)).digest("hex");
}

function checkSum(archive) {
  const sumFile = `${archive}.sha256`;
  if (!existsSync(sumFile)) throw new Error(`missing ${sumFile}`);
  const want = readFileSync(sumFile, "utf8").trim().split(/\s+/)[0].toLowerCase();
  if (sha256(archive) !== want) throw new Error(`${archive}: sha256 does not match its .sha256 file`);
}

function extract(archive, into) {
  if (archive.endsWith(".zip")) execFileSync("unzip", ["-q", "-o", archive, "-d", into]);
  else execFileSync("tar", ["-xzf", archive, "-C", into]);
}

export function build(version, archives, out, only) {
  if (!validVersion(version)) throw new Error(`not a version like 1.2.3: ${version}`);
  rmSync(out, { recursive: true, force: true });
  mkdirSync(out, { recursive: true });
  const platforms = PLATFORMS.filter((p) => !only || only.includes(p.suffix));

  for (const p of platforms) {
    const archive = join(archives, p.archive);
    if (!existsSync(archive)) throw new Error(`missing ${archive}`);
    checkSum(archive);
    const dir = join(out, `forge-agent-${p.suffix}`);
    const scratch = mkdtempSync(join(tmpdir(), "forge-npm-"));
    try {
      extract(archive, scratch);
      const exe = p.os === "win32" ? "forge.exe" : "forge";
      mkdirSync(join(dir, "bin"), { recursive: true });
      cpSync(join(scratch, exe), join(dir, "bin", exe));
      if (p.os !== "win32") chmodSync(join(dir, "bin", exe), 0o755);
    } finally {
      rmSync(scratch, { recursive: true, force: true });
    }
    writeFileSync(
      join(dir, "package.json"),
      JSON.stringify(
        {
          name: `${SCOPE}/forge-agent-${p.suffix}`,
          version,
          description: `The forge binary for ${p.os} ${p.cpu}. Install ${SCOPE}/forge-agent, not this.`,
          license: "MIT",
          repository: { type: "git", url: "git+https://github.com/adeshboudh/forge-agent.git" },
          os: [p.os],
          cpu: [p.cpu],
          files: ["bin"],
        },
        null, 2,
      ) + "\n",
    );
  }

  // The launcher package, with versions pinned to this release.
  const main = join(out, "forge-agent");
  cpSync(join(here, "..", "npm", "forge-agent"), main, { recursive: true });
  const manifest = JSON.parse(readFileSync(join(main, "package.json"), "utf8"));
  manifest.version = version;
  manifest.optionalDependencies = Object.fromEntries(
    platforms.map((p) => [`${SCOPE}/forge-agent-${p.suffix}`, version]),
  );
  writeFileSync(join(main, "package.json"), JSON.stringify(manifest, null, 2) + "\n");
  chmodSync(join(main, "bin", "forge.js"), 0o755);
  return readdirSync(out).sort();
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [version, archives, out] = process.argv.slice(2);
  if (!version || !archives || !out) {
    console.error("usage: node scripts/npm-build.mjs <version> <archives-dir> <out-dir>");
    process.exit(2);
  }
  try {
    for (const name of build(version, resolve(archives), resolve(out))) console.log(name);
  } catch (error) {
    console.error(`npm-build: ${error.message}`);
    process.exit(1);
  }
}
