# Installing forge: what exists and why (2026-12-20)

Every method reads the same thing: the archives `release.yml` attaches to a GitHub release. None builds its own
binary, so they cannot drift from each other.

| Method | Platforms | How it works | Updates with |
|---|---|---|---|
| `curl ... install.sh \| sh` | Linux, macOS (x64, arm64) | downloads the archive, checks its sha256 | `forge update` |
| `irm ... install.ps1 \| iex` | Windows x64 | same, a zip | `forge update` |
| `npm i -g @adeshboudh/forge-agent` / `bun add -g @adeshboudh/forge-agent` | Linux, macOS, Windows (x64, arm64) | see below | `npm i -g @adeshboudh/forge-agent@latest` |
| `brew install adeshboudh/forge/forge-agent` | macOS, Linux (x64, arm64) | a formula over the same archives (`scripts/brew-formula.mjs`) | `brew upgrade forge-agent` |
| `scoop install forge-agent` (own bucket) | Windows x64, arm64 | `scripts/scoop-manifest.mjs`; has `autoupdate`, so the bucket's CI bumps it | `scoop update forge-agent` |
| `winget install adeshboudh.forge` | Windows x64, arm64 | `scripts/winget-manifest.mjs`: three files, submitted by pull request to microsoft/winget-pkgs | `winget upgrade` |
| `yay -S forge-agent-bin` | Arch x64, arm64 | `scripts/aur-pkgbuild.mjs` | the AUR helper |
| `nix-build` of `forge-agent.nix` | Linux, macOS (x64, arm64) | `scripts/nix-expr.mjs`, `autoPatchelfHook` on Linux | rebuild with the new file |
| `cargo install --git ...` | anything with Rust 1.91 | builds from source | the same command with `--force` |

## npm and bun

**Names (2026-12-31):** the packages are `@adeshboudh/forge-agent` and `@adeshboudh/forge-agent-<os>-<cpu>`. Without the
scope, npm accepted the four Linux and macOS packages and then refused `forge-agent-win32-arm64` ("Package name triggered
spam detection"). The launcher is published last, so it never existed and nobody could install forge from npm. Rejected:
asking npm support for the short names, which leaves the release waiting on somebody else. The notes below use the short
names from before. Checked with 0.3.1 from the registry: npm on Windows and Linux (x64), and bun on Windows.

Sources read: none for this note; the layout (a launcher plus one package per platform, chosen by `os`/`cpu` in
`optionalDependencies`) is what I remember esbuild and biome doing, not something I re-read today. I tested the
mechanism itself with real npm (Node 26) and real bun, below.

- **Chosen:** `forge-agent` is a 40-line launcher (`npm/forge-agent/bin/forge.js`). The binary is in
  `forge-agent-<os>-<cpu>`, listed in `optionalDependencies`. npm and bun install only the one whose `os` and `cpu`
  match the machine.
- **Rejected:** one package with a `postinstall` that downloads the archive. `npm --ignore-scripts` skips it, and bun
  does not run a dependency's postinstall unless it is trusted, so the install would succeed and leave no program.
- **Cost:** five extra packages in the registry per release, and the launcher is a Node process in front of the
  binary (measured: about 40 ms more per start, 62 ms against 20 ms for `--version`, and Node must be installed, `engines` says 18 or newer).
- `scripts/npm-build.mjs <version> <archives> <out>` builds the packages from the release archives and checks each
  `.sha256`. `release.yml` job `npm` runs it on a tag and publishes with provenance when `NPM_TOKEN` is set, and skips
  (does not fail) when it is not.
- `forge update` refuses to touch a copy under a `node_modules` folder and says which npm/bun command to use.

Evidence: `node --test npm/test` (9 tests: version check, one executable per platform, pinned versions, the launcher's
table equals the build's, corrupt or missing archive refused, arguments and exit code pass through, a missing
platform package gives a message). Then by hand: five packages built from archives of the debug binary (including a
zip for Windows), `npm install -g` of the two local tarballs ran `forge --version`, `forge ps`, and a bad flag exited
2; `bun add -g` of the same ran `forge --version`.

Not proven: a real install from the registry (nothing is published; the names `forge-agent` and
`forge-agent-<os>-<cpu>` were free when I asked the registry today), a Windows run, a macOS run, `npm publish` in CI.

## Not built yet

- Every channel above except curl, PowerShell and cargo is a file `release.yml` attaches and a person publishes: the npm
  token, the tap, the Scoop bucket, the winget pull request, the AUR push, a nixpkgs or flake home. None exists yet.

- Signed releases. The sha256 file sits beside the archive, so it catches corruption, not a compromised release.

## Homebrew

`scripts/brew-formula.mjs <version> <archives>` writes `forge-agent.rb` from the archives' `.sha256` files; the release
job attaches it to the GitHub release. Not automated: copying it into the tap repo (`adeshboudh/homebrew-forge`,
`Formula/forge-agent.rb`) and pushing needs a token for that repo. NAIVE: by hand per release; a tap-bump step in
`release.yml` is the next improvement once the repo exists.
Named `forge-agent`, not `forge`: I did not check whether `forge` is taken in homebrew-core, so I avoided the question.
Evidence: 5 tests in `npm/test/brew.test.mjs` (addresses and checksums per platform, refusals, the output passes
`ruby -c`). Not run: `brew audit`, `brew install`, `brew test` (no Homebrew on this machine), so whether brew accepts
the formula is unproven.
`forge update` on a Cellar path says `brew upgrade forge-agent`.

## musl and Windows arm64 (added 2026-12-20)

`release.yml` now also builds `x86_64`/`aarch64-unknown-linux-musl` (with `musl-tools`; `ring` needs a C compiler) and
`aarch64-pc-windows-msvc` (natively on `windows-11-arm`). `install.sh` picks musl when `ldd --version` names it or a
`/lib/ld-musl-*.so.1` loader exists; `install.ps1` picks the build from `PROCESSOR_ARCHITECTURE`; both take a
`FORGE_TARGET` override. The npm launcher gets `win32-arm64`. Not done: npm on musl (needs libc detection in the
launcher and a `libc` field on the packages), and brew has no musl case (Homebrew on Linux is glibc).
Evidence: `tests/install_sh.rs` (4 tests, with a stand-in `ldd`; turning detection off fails two). NOT proven:
the new `release.yml` jobs have never run, and I could not build musl here (no `x86_64-linux-musl-gcc`; `cargo check
--target x86_64-unknown-linux-musl` stops in `ring`'s build script). Whether `windows-11-arm` and `ubuntu-22.04-arm`
musl builds succeed is found out by the first tag. A release made before this has no musl archive, so an Alpine
machine gets "is there a release for ...-musl?" instead of a glibc loader error.

## Scoop, winget, AUR, Nix (added 2026-12-20)

One generator per channel in `scripts/`, one test file each in `npm/test/` (29 tests in all with npm and Homebrew).
They share the rule: read the release's `.sha256` files, refuse a bad version, write the text, publish nothing.

| Channel | Verified how | Not verified |
|---|---|---|
| Scoop | JSON shape and hashes by test; `forge update` leaves a copy in Scoop's folder layout alone (2026-12-30) | `scoop install`, the `autoupdate` block against a real bucket |
| winget | fields and upper-case hashes by test | `winget validate` (Windows only), and the field names themselves: written from memory of schema 1.6.0 |
| AUR | `makepkg --printsrcinfo` accepts it, and `makepkg` built a package from it against a local archive: `/usr/bin/forge` was inside | a real AUR push; the archive had debug symbols, hence `options=('!debug')` |
| Nix | hex-to-SRI conversion by test | everything else: no Nix here, so it was never parsed or built |

A pre-release tag (`v0.3.0-rc.1`) gets no PKGBUILD, because `pkgver` cannot hold a hyphen.
