#!/bin/sh
# Fetches the Ableton Link source the optional Link plugin is built from
# (crates/lsr-plugin-link; PRD A14, A115), pinned in packaging/link/link.env,
# checks both archives' SHA-256 and unpacks them into
# crates/lsr-plugin-link/link-src/ (ignored by Git), as Link's own submodule
# layout has them:
#
#   link-src/link/                            Link (include/, extensions/abl_link/)
#   link-src/link/modules/asio-standalone/    asio (BSL-1.0), Link's dependency
#   link-src/archives/                        both archives as downloaded, so a
#                                             built plugin ships its source (GPL)
#
# Link is GPL-2.0-or-later: it is never part of the core crates or the
# app's own build. Without this folder the plugin builds as a stub that
# says Link is not in it. Re-running replaces the folder.
#
#   packaging/link/fetch-link.sh
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
. "$here/link.env"
dest="$root/crates/lsr-plugin-link/link-src"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

fetch() { # url sha256 file
    curl -fsSL --retry 3 -o "$work/$3" "$1"
    if command -v sha256sum > /dev/null 2>&1; then
        got=$(sha256sum "$work/$3" | cut -d' ' -f1)
    else
        got=$(shasum -a 256 "$work/$3" | cut -d' ' -f1)
    fi
    if [ "$got" != "$2" ]; then
        echo "error: $3: SHA-256 $got, expected $2" >&2
        exit 1
    fi
}
fetch "$LINK_URL" "$LINK_SHA256" link.tar.gz
fetch "$ASIO_URL" "$ASIO_SHA256" asio.tar.gz

mkdir -p "$work/x"
tar -xzf "$work/link.tar.gz" -C "$work/x"
tar -xzf "$work/asio.tar.gz" -C "$work/x"
rm -rf "$dest"
mkdir -p "$dest"
mv "$work/x/link-Link-$LINK_VERSION" "$dest/link"
rm -rf "$dest/link/modules/asio-standalone"
mv "$work/x/asio-$ASIO_COMMIT" "$dest/link/modules/asio-standalone"
mkdir -p "$dest/archives"
mv "$work/link.tar.gz" "$dest/archives/link-Link-$LINK_VERSION.tar.gz"
mv "$work/asio.tar.gz" "$dest/archives/asio-$ASIO_COMMIT.tar.gz"
printf 'Link %s, asio %s\n' "$LINK_VERSION" "$ASIO_COMMIT" > "$dest/VERSION"
echo "$dest"
