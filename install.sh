#!/usr/bin/env bash
# Install theia.
#
# Downloads a prebuilt binary when there is one for this machine, and
# builds from source otherwise. Either way `theia` ends up on your PATH.
#
#   ./install.sh                 # prebuilt if possible, else build
#   ./install.sh --build         # always build from source
#   BINDIR=~/bin ./install.sh    # somewhere else
set -euo pipefail

REPO="milescoviello/theia"
bindir="${BINDIR:-$HOME/.local/bin}"
here="$(cd "$(dirname "$0")" && pwd)"
force_build=0
[ "${1:-}" = "--build" ] && force_build=1

say() { printf '%s\n' "$*"; }
tmp=""
trap 'if [ -n "$tmp" ]; then rm -rf "$tmp"; fi' EXIT
have() { command -v "$1" >/dev/null 2>&1; }

asset_for_platform() {
    local os arch
    case "$(uname -s)" in
        Linux) os=linux ;;
        Darwin) os=macos ;;
        *) return 1 ;;
    esac
    case "$(uname -m)" in
        x86_64 | amd64) arch=x86_64 ;;
        aarch64 | arm64) arch=aarch64 ;;
        *) return 1 ;;
    esac
    printf 'theia-%s-%s.tar.gz' "$arch" "$os"
}

# coreutils calls it sha256sum; macOS calls it shasum.
sha256_of() {
    if have sha256sum; then
        sha256sum "$1" | awk '{print $1}'
    elif have shasum; then
        shasum -a 256 "$1" | awk '{print $1}'
    fi
}

fetch_prebuilt() {
    have curl || return 1
    local url name want got
    name="$(asset_for_platform)" || return 1
    url="https://github.com/$REPO/releases/latest/download/$name"
    tmp="$(mktemp -d)"
    say "fetching the latest release for $(uname -s) $(uname -m)…"
    curl -fsSL "$url" -o "$tmp/f.tar.gz" || return 1
    # A release without a checksum is not trusted: build instead.
    curl -fsSL "$url.sha256" -o "$tmp/f.sha256" || return 1
    want="$(awk '{print $1}' "$tmp/f.sha256")"
    got="$(sha256_of "$tmp/f.tar.gz")"
    if [ -z "$want" ] || [ "$want" != "$got" ]; then
        say "checksum did not match; building from source instead"
        return 1
    fi
    tar -C "$tmp" -xzf "$tmp/f.tar.gz" || return 1
    mkdir -p "$bindir"
    install -m755 "$tmp/theia" "$bindir/theia"
}

build_from_source() {
    have cargo || {
        say "no prebuilt binary for $(uname -s) $(uname -m), and no cargo to build with."
        say "install Rust from https://rustup.rs and run this again."
        exit 1
    }
    [ -f "$here/Cargo.toml" ] || {
        say "building needs a clone: git clone https://github.com/$REPO && cd theia && ./install.sh --build"
        exit 1
    }
    say "building…"
    cargo build --release --manifest-path "$here/Cargo.toml"
    mkdir -p "$bindir"
    install -m755 "$here/target/release/theia" "$bindir/theia"
}

if [ "$force_build" = 1 ] || ! fetch_prebuilt; then
    build_from_source
fi
say "installed $bindir/theia"

# `th` is the short name, as `mn` is for mnemosyne. Only claimed if free:
# never replace someone's existing `th`.
if [ -L "$bindir/th" ] && [ "$(readlink "$bindir/th")" = "theia" ]; then
    :
elif [ -e "$bindir/th" ] || have th; then
    say "not adding th: you already have one ($(command -v th || echo "$bindir/th"))"
else
    ln -s theia "$bindir/th"
    say "installed $bindir/th -> theia"
fi

case ":$PATH:" in
    *":$bindir:"*) ;;
    *)
        say ""
        say "$bindir is not on your PATH. Add it:"
        case "${SHELL##*/}" in
            fish) say "    fish_add_path $bindir" ;;
            *) say "    echo 'export PATH=\"$bindir:\$PATH\"' >> ~/.${SHELL##*/}rc" ;;
        esac
        ;;
esac

say ""
if [ -f "${XDG_CONFIG_HOME:-$HOME/.config}/theia/config.toml" ]; then
    say "done. run: theia"
else
    say "done. to start:"
    say "    theia --write-config     # then add a Proxmox node or some hosts"
    say "    theia --check            # see what it can reach, and why not"
    say "    theia"
fi
