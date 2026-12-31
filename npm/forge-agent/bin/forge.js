#!/usr/bin/env node
// Launcher for the `forge` binary. This package holds no program of its own:
// npm installed exactly one `@adeshboudh/forge-agent-<os>-<cpu>` package beside it (the
// others were skipped because their package.json says "os"/"cpu" differently),
// and that package holds the binary. This file finds it and runs it.
//
// Why not a postinstall script that downloads the binary: npm's
// `--ignore-scripts` and bun's default (it does not run a dependency's
// postinstall unless trusted) both skip it, and the install would "succeed"
// with no program. Packages that carry the binary need no script at all.
"use strict";

const { spawnSync } = require("node:child_process");
const path = require("node:path");

// Node's names -> the package suffix. Must match scripts/npm-build.mjs.
const TARGETS = {
  "linux-x64": "linux-x64",
  "linux-arm64": "linux-arm64",
  "darwin-x64": "darwin-x64",
  "darwin-arm64": "darwin-arm64",
  "win32-x64": "win32-x64",
  "win32-arm64": "win32-arm64",
};

const key = `${process.platform}-${process.arch}`;
const suffix = TARGETS[key];
if (!suffix) {
  console.error(
    `forge: no prebuilt binary for ${key}. Build it instead: ` +
      "cargo install --git https://github.com/adeshboudh/forge-agent",
  );
  process.exit(1);
}

const pkg = `@adeshboudh/forge-agent-${suffix}`;
const exe = process.platform === "win32" ? "forge.exe" : "forge";
let binary;
try {
  binary = path.join(
    path.dirname(require.resolve(`${pkg}/package.json`)),
    "bin",
    exe,
  );
} catch {
  console.error(
    `forge: the package ${pkg} is missing. It is installed beside @adeshboudh/forge-agent ` +
      "unless optional dependencies were turned off (npm --omit=optional, " +
      "bun --omit optional). Reinstall without that.",
  );
  process.exit(1);
}

// stdio is inherited, so the full-screen interface gets the real terminal.
const result = spawnSync(binary, process.argv.slice(2), { stdio: "inherit" });
if (result.error) {
  console.error(`forge: cannot run ${binary}: ${result.error.message}`);
  process.exit(1);
}
if (result.signal) {
  // Died of a signal: re-raise it, so a shell sees the same exit as a direct run.
  process.kill(process.pid, result.signal);
} else {
  process.exit(result.status ?? 1);
}
