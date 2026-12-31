#!/bin/sh
# Writes THIRD-PARTY-NOTICES.txt for one installer (audit 2026-11-14 B3):
# every Rust crate linked into the Lasair programs for that target, with its
# licence text (cargo-about with about.toml, as JSON), rendered by
# third-party-notices.py with the copyright notices in notices-copyright.toml
# for crates that publish none, then one section per non-Rust component the
# installer carries, each a title and a file holding its licence and notices.
# Fails when a crate's licence is not one about.toml (mirroring deny.toml)
# accepts, when a crate's notice is still a template, or when cargo-about is
# not the version pinned in packaging/tools.env. Used by build-dmg.sh and
# build-appimage.sh; build-msi.ps1 does the same in PowerShell.
#
#   packaging/third-party-notices.sh <target-triple> <python3> <out-file> [<title> <file>]...
#
# <python3> is the bundled CPython (standard library only).
set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/.." && pwd)
# shellcheck source=tools.env
. "$HERE/tools.env"
USAGE="usage: third-party-notices.sh <target-triple> <python3> <out-file> [<title> <file>]..."
TRIPLE=${1:?$USAGE}
PYTHON=${2:?$USAGE}
OUT=${3:?$USAGE}
shift 3
[ $(($# % 2)) -eq 0 ] || { echo "error: each component needs a title and a file" >&2; exit 1; }

GOT=$(cargo about --version 2> /dev/null | cut -d ' ' -f 2 || true)
if [ "$GOT" != "$CARGO_ABOUT_VERSION" ]; then
    echo "error: cargo-about $CARGO_ABOUT_VERSION is needed (found: ${GOT:-none}):" >&2
    echo "  cargo install cargo-about --locked --features cli --version $CARGO_ABOUT_VERSION" >&2
    exit 1
fi

# The workspace's normal dependencies for this target, which are the crates
# in lsr-app, lsr-cli and lsr-plugin-ndi (in the installers, PRD A122) as
# long as the plugins that are not shipped (the other lsr-plugin-*, outside
# the core licence policy) have no dependencies of their own; about.toml drops build and dev dependencies and the workspace's own
# crates. cargo-about scans one package or the whole workspace, so check that.
# Each command's output goes to a file first, so a failing command fails here.
cd "$ROOT"
WORK="$OUT.work"
rm -rf "$WORK"
mkdir -p "$WORK"
trap 'rm -rf "$WORK"' EXIT
cargo metadata --format-version 1 --no-deps > "$WORK/metadata.json"
"$PYTHON" -I -c 'import json, sys
for p in json.load(open(sys.argv[1]))["packages"]:
    if p["name"].startswith("lsr-plugin-") and p["name"] != "lsr-plugin-ndi":
        print(p["name"])' "$WORK/metadata.json" > "$WORK/plugins.txt"
while IFS= read -r p; do
    cargo tree -p "$p" -e normal --target "$TRIPLE" --prefix none -f '{p}' > "$WORK/tree.txt"
    if grep -v -q '^lsr-plugin-' "$WORK/tree.txt"; then
        echo "error: $p has dependencies; the notices would list crates the installers do not ship." >&2
        echo "  Generate them per shipped package instead (packaging/third-party-notices.sh)." >&2
        exit 1
    fi
done < "$WORK/plugins.txt"

cargo about generate --workspace --locked --fail --target "$TRIPLE" \
    -c about.toml --format json -o "$WORK/about.json"
"$PYTHON" -I "$HERE/third-party-notices.py" "$WORK/about.json" "$HERE/notices-copyright.toml" "$OUT" "$@"
