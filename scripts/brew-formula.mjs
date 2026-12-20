#!/usr/bin/env node
// Write the Homebrew formula for a release. Nothing is pushed anywhere.
//
//   node scripts/brew-formula.mjs <version> <archives-dir> > forge-agent.rb
//
// The formula installs the prebuilt archives release.yml attaches to the
// GitHub release (the same ones install.sh and the npm packages use), so it is
// copied into a tap repository (adeshboudh/homebrew-forge, Formula/forge-agent.rb)
// and brew does the rest. The sha256 values come from the .sha256 files that
// sit beside each archive.
//
// The formula is named forge-agent, not forge: I am not sure the name `forge`
// is free in homebrew-core, and a tap formula with a core name makes the
// unqualified `brew install forge` ambiguous. The program it installs is still
// `forge`.
import { existsSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const REPO = "adeshboudh/forge-agent";

// brew's four blocks, in the order they appear in the file.
const BLOCKS = [
  { on: "macos", cpu: "arm", archive: "forge-aarch64-apple-darwin.tar.gz" },
  { on: "macos", cpu: "intel", archive: "forge-x86_64-apple-darwin.tar.gz" },
  { on: "linux", cpu: "arm", archive: "forge-aarch64-unknown-linux-gnu.tar.gz" },
  { on: "linux", cpu: "intel", archive: "forge-x86_64-unknown-linux-gnu.tar.gz" },
];

export function validVersion(v) {
  return /^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/.test(v);
}

function sum(dir, archive) {
  const file = join(dir, `${archive}.sha256`);
  if (!existsSync(file)) throw new Error(`missing ${file}`);
  const hash = readFileSync(file, "utf8").trim().split(/\s+/)[0].toLowerCase();
  if (!/^[0-9a-f]{64}$/.test(hash)) throw new Error(`${file} does not hold a sha256`);
  return hash;
}

export function formula(version, dir) {
  if (!validVersion(version)) throw new Error(`not a version like 1.2.3: ${version}`);
  const lines = [
    "class ForgeAgent < Formula",
    '  desc "Educational reimplementation of a production coding-agent harness"',
    `  homepage "https://github.com/${REPO}"`,
    `  version "${version}"`,
    '  license "MIT"',
    "",
  ];
  for (const on of ["macos", "linux"]) {
    lines.push(`  on_${on} do`);
    for (const b of BLOCKS.filter((x) => x.on === on)) {
      lines.push(
        `    on_${b.cpu} do`,
        `      url "https://github.com/${REPO}/releases/download/v${version}/${b.archive}"`,
        `      sha256 "${sum(dir, b.archive)}"`,
        "    end",
      );
    }
    lines.push("  end", "");
  }
  lines.push(
    "  def install",
    '    bin.install "forge"',
    "  end",
    "",
    "  test do",
    '    assert_match version.to_s, shell_output("#{bin}/forge --version")',
    "  end",
    "end",
    "",
  );
  return lines.join("\n");
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [version, dir] = process.argv.slice(2);
  if (!version || !dir) {
    console.error("usage: node scripts/brew-formula.mjs <version> <archives-dir> > forge-agent.rb");
    process.exit(2);
  }
  try {
    process.stdout.write(formula(version, resolve(dir)));
  } catch (error) {
    console.error(`brew-formula: ${error.message}`);
    process.exit(1);
  }
}
