#!/bin/sh
# Builds the optional Ableton Link plugin (crates/lsr-plugin-link; PRD A14,
# A115) from the pinned Link source and lays it out with its licences:
#
#   <out>/liblsr_plugin_link.dylib   (lsr_plugin_link.dll, liblsr_plugin_link.so)
#   <out>/LICENSE-GPL-2.0.md         Link's licence, and so the plugin's
#   <out>/Link-LICENSE.md            Ableton's notice
#   <out>/asio-LICENSE_1_0.txt       asio (Boost Software Licence)
#   <out>/SOURCE.txt                 what the source below is
#   <out>/source/                    the complete source (GPL section 3a):
#                                    the plugin crate, Link and asio as fetched
#
# The plugin is GPL-2.0-or-later and ships apart from the app, as its own
# download (never in the same bundle as another plugin under other terms):
# install it by copying the library into the per-user Plugins folder
# (docs/link.md). On macOS the library is signed ad hoc.
#
#   packaging/link/build-plugin.sh <out-folder>
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
out=${1:?usage: build-plugin.sh <out-folder>}
mkdir -p "$out"
out=$(cd "$out" && pwd)
. "$here/link.env"
src="$root/crates/lsr-plugin-link/link-src"
if [ ! -f "$src/VERSION" ] || ! grep -q "Link $LINK_VERSION, asio $ASIO_COMMIT" "$src/VERSION"; then
    "$here/fetch-link.sh" > /dev/null
fi
cd "$root"
cargo build --release -p lsr-plugin-link
case "$(uname -s)" in
    Darwin) lib=liblsr_plugin_link.dylib ;;
    MINGW*|MSYS*|CYGWIN*) lib=lsr_plugin_link.dll ;;
    *) lib=liblsr_plugin_link.so ;;
esac
cp "target/release/$lib" "$out/"
if [ "$(uname -s)" = Darwin ]; then
    codesign --force --sign - "$out/$lib"
fi
cp "$src/link/GNU-GPL-v2.0.md" "$out/LICENSE-GPL-2.0.md"
cp "$src/link/LICENSE.md" "$out/Link-LICENSE.md"
cp "$src/link/modules/asio-standalone/LICENSE_1_0.txt" "$out/asio-LICENSE_1_0.txt"
mkdir -p "$out/source"
cp "$src/archives/"*.tar.gz "$out/source/"
tar -czf "$out/source/lsr-plugin-link.tar.gz" -C "$root/crates" \
    --exclude lsr-plugin-link/link-src lsr-plugin-link
cp -R "$here" "$out/source/packaging-link"
commit=$(git rev-parse HEAD 2>/dev/null || echo unknown)
cat > "$out/SOURCE.txt" <<NOTE
Lasair's Ableton Link plugin, GPL-2.0-or-later.

Its complete source is in source/ beside this file: the plugin crate
(lsr-plugin-link.tar.gz; crates/lsr-plugin-link in the Lasair repository,
https://github.com/Fiavaion/Lasair, commit $commit), Ableton Link
$LINK_VERSION and asio $ASIO_COMMIT as fetched (their archives), and the
scripts that fetch them and build it (packaging-link/). Build it with
packaging/link/build-plugin.sh from a Lasair checkout of that commit.
NOTE
echo "$out/$lib"
