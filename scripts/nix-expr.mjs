#!/usr/bin/env node
// Write a Nix package expression for a release. Nothing is pushed anywhere.
//
//   node scripts/nix-expr.mjs <version> <archives-dir> > forge-agent.nix
//   nix-build -E 'with import <nixpkgs> {}; callPackage ./forge-agent.nix {}'
//
// It fetches the Linux and macOS archives release.yml attaches (hashes from the
// .sha256 files, converted to Nix's base64 "sha256-..." form). On Linux the
// glibc build needs its loader and libc pointed at the store, which
// autoPatchelfHook does.
//
// UNVERIFIED: there is no Nix on the machine this was written on, so the
// expression was never evaluated or built. Treat it as a draft: run the
// nix-build line above before relying on it.
import { existsSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const REPO = "adeshboudh/forge-agent";
const SYSTEMS = [
  { nix: "x86_64-linux", archive: "forge-x86_64-unknown-linux-gnu.tar.gz" },
  { nix: "aarch64-linux", archive: "forge-aarch64-unknown-linux-gnu.tar.gz" },
  { nix: "x86_64-darwin", archive: "forge-x86_64-apple-darwin.tar.gz" },
  { nix: "aarch64-darwin", archive: "forge-aarch64-apple-darwin.tar.gz" },
];

export function validVersion(v) {
  return /^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/.test(v);
}

/** The archive's hash as Nix writes it: "sha256-" and the base64 of the digest. */
export function sri(dir, archive) {
  const file = join(dir, `${archive}.sha256`);
  if (!existsSync(file)) throw new Error(`missing ${file}`);
  const hex = readFileSync(file, "utf8").trim().split(/\s+/)[0].toLowerCase();
  if (!/^[0-9a-f]{64}$/.test(hex)) throw new Error(`${file} does not hold a sha256`);
  return `sha256-${Buffer.from(hex, "hex").toString("base64")}`;
}

export function expression(version, dir) {
  if (!validVersion(version)) throw new Error(`not a version like 1.2.3: ${version}`);
  const sources = SYSTEMS.map(
    (s) =>
      `    ${s.nix} = {\n` +
      `      url = "https://github.com/${REPO}/releases/download/v\${version}/${s.archive}";\n` +
      `      hash = "${sri(dir, s.archive)}";\n    };\n`,
  ).join("");
  return `{ lib, stdenv, fetchurl, autoPatchelfHook }:

let
  version = "${version}";
  sources = {
${sources}  };
  src = sources.\${stdenv.hostPlatform.system}
    or (throw "forge-agent: no prebuilt binary for \${stdenv.hostPlatform.system}");
in
stdenv.mkDerivation {
  pname = "forge-agent";
  inherit version;
  src = fetchurl { inherit (src) url hash; };
  sourceRoot = ".";
  nativeBuildInputs = lib.optionals stdenv.hostPlatform.isLinux [ autoPatchelfHook ];
  buildInputs = lib.optionals stdenv.hostPlatform.isLinux [ stdenv.cc.cc.lib ];
  installPhase = ''
    install -Dm755 forge $out/bin/forge
  '';
  meta = {
    description = "Educational reimplementation of a production coding-agent harness";
    homepage = "https://github.com/${REPO}";
    license = lib.licenses.mit;
    mainProgram = "forge";
    platforms = builtins.attrNames sources;
  };
}
`;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [version, dir] = process.argv.slice(2);
  if (!version || !dir) {
    console.error("usage: node scripts/nix-expr.mjs <version> <archives-dir> > forge-agent.nix");
    process.exit(2);
  }
  try {
    process.stdout.write(expression(version, resolve(dir)));
  } catch (error) {
    console.error(`nix-expr: ${error.message}`);
    process.exit(1);
  }
}
