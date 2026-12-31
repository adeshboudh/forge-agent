#!/bin/sh
# Install the `forge` binary from a GitHub release.
#
#   curl -fsSL https://raw.githubusercontent.com/adeshboudh/forge-agent/main/scripts/install.sh | sh
#
# Options (environment):
#   FORGE_VERSION      tag to install, e.g. v0.1.0 (default: latest release)
#   FORGE_INSTALL_DIR  where to put the binary (default: ~/.local/bin)
#   FORGE_TARGET       build to fetch instead of the detected one, e.g. x86_64-unknown-linux-musl
#   FORGE_RELEASE_URL  base URL holding forge-<target>.tar.gz (for testing; file:// works)
#   FORGE_LOADER_DIR   where to look for a musl loader (default /lib; for testing, so a
#                      test does not depend on which libc the machine running it has)
#
# This is the toy version of an installer: it trusts GitHub over HTTPS and
# checks a sha256 that is published next to the tarball. That catches a
# truncated or corrupted download, NOT a compromised release. Production
# installers sign releases (minisign, cosign, or Apple/Windows code signing).
set -eu

REPO="adeshboudh/forge-agent"

fail() { printf 'forge install: %s\n' "$1" >&2; exit 1; }

# Windows has its own installer, scripts/install.ps1 (this one runs only under
# Linux, macOS or WSL).
case "$(uname -s)" in
  Linux)  os=unknown-linux-gnu ;;
  Darwin) os=apple-darwin ;;
  MINGW*|MSYS*|CYGWIN*) fail "this is Windows: in PowerShell run: irm https://raw.githubusercontent.com/$REPO/main/scripts/install.ps1 | iex" ;;
  *) fail "unsupported OS '$(uname -s)'" ;;
esac
case "$(uname -m)" in
  x86_64|amd64)  arch=x86_64 ;;
  aarch64|arm64) arch=aarch64 ;;
  *) fail "unsupported CPU '$(uname -m)'" ;;
esac
# Alpine and other musl systems cannot run the glibc build: the dynamic loader
# it asks for does not exist there. `ldd --version` names musl on stderr (and
# exits non-zero, so the status is ignored); the loader file is the fallback.
if [ "$os" = unknown-linux-gnu ]; then
  if (ldd --version 2>&1 || true) | grep -qi musl; then os=unknown-linux-musl
  else
    for loader in "${FORGE_LOADER_DIR:-/lib}"/ld-musl-*.so.1; do
      [ -e "$loader" ] && { os=unknown-linux-musl; break; }
    done
  fi
fi
target="${FORGE_TARGET:-$arch-$os}"

if [ -n "${FORGE_RELEASE_URL:-}" ]; then
  base="$FORGE_RELEASE_URL"
elif [ -n "${FORGE_VERSION:-}" ]; then
  base="https://github.com/$REPO/releases/download/$FORGE_VERSION"
else
  base="https://github.com/$REPO/releases/latest/download"
fi

command -v curl >/dev/null 2>&1 || fail "curl is required"
command -v tar  >/dev/null 2>&1 || fail "tar is required"
if command -v sha256sum >/dev/null 2>&1; then sha() { sha256sum "$1" | cut -d' ' -f1; }
elif command -v shasum  >/dev/null 2>&1; then sha() { shasum -a 256 "$1" | cut -d' ' -f1; }
else fail "sha256sum or shasum is required"; fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT INT TERM

name="forge-$target.tar.gz"
printf 'downloading %s\n' "$base/$name"
# A bar for a person to watch; quiet in a pipe or a log.
if [ -t 2 ]; then show=--progress-bar; else show=-sS; fi
curl -fL "$show" "$base/$name"  -o "$tmp/$name"        || fail "download failed (is there a release for $target?)"
curl -fsSL "$base/$name.sha256" -o "$tmp/$name.sha256" || fail "checksum download failed"

want="$(cut -d' ' -f1 "$tmp/$name.sha256")"
got="$(sha "$tmp/$name")"
[ "$want" = "$got" ] || fail "checksum mismatch (wanted $want, got $got). Nothing was installed."

tar -xzf "$tmp/$name" -C "$tmp" forge || fail "the archive has no 'forge' binary"

dir="${FORGE_INSTALL_DIR:-$HOME/.local/bin}"
mkdir -p "$dir"
# Install beside the target, then rename: replacing a running binary in place
# fails with "text file busy" on Linux, a rename does not.
cp "$tmp/forge" "$dir/.forge.new"
chmod 755 "$dir/.forge.new"
mv -f "$dir/.forge.new" "$dir/forge"

printf 'installed %s\n' "$dir/forge"
case ":$PATH:" in
  *":$dir:"*) ;;
  *) printf 'note: %s is not on your PATH. Add this to your shell profile:\n  export PATH="%s:$PATH"\n' "$dir" "$dir" ;;
esac
printf '\n \\\n  \\    *\n  /\n /    ___   forge\n\n'
printf 'next: run `forge`, then type /connect to add a provider key.\n'
