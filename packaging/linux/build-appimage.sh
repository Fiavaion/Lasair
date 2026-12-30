#!/bin/sh
# Builds an AppImage of Lasair (FR-H5, Linux best-effort). Bundles the app,
# the CLI, the examples and CPython (the pinned python-build-standalone
# runtime, packaging/python-runtime.env, in usr/lib/lasair/python; PRD
# A68) and the AI Host in usr/lib/lasair/ai-host; system libraries (Vulkan driver, ALSA, X11 or Wayland) come from the
# host. usr/share/lasair/THIRD-PARTY-NOTICES.txt carries every Rust crate's
# licence, CPython's and (when bundled) FFmpeg's
# (packaging/third-party-notices.sh; needs cargo-about, packaging/tools.env).
# Never installs anything.
#
#   packaging/linux/build-appimage.sh
#
# Environment (all optional):
#   LSR_BUNDLE_FFMPEG=1  also build the LGPL FFmpeg from source
#                      (packaging/ffmpeg/build-ffmpeg.sh; needs nasm, make,
#                      pkg-config), build the programs with the `ffmpeg`
#                      feature against it and ship its shared libraries in
#                      usr/lib/lasair/ffmpeg (PRD A23). Off by default until a
#                      dry run has been checked; without it only HAP and
#                      stills play
#   LSR_VERSION        version in the file name (default: the workspace version)
#   LSR_SKIP_BUILD=1   use the binaries already in the target folder
#   CARGO_TARGET_DIR   as for cargo (default: target)
#   LSR_DIST           output folder (default: dist)
#   APPIMAGETOOL       path to appimagetool; otherwise the pinned release
#                      (below) is downloaded into $LSR_DIST/tools and checked
#                      against its SHA-256. The AppImage runtime it embeds
#                      is always the pinned one (--runtime-file)
set -eu

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
cd "$ROOT"
TARGET=${CARGO_TARGET_DIR:-$ROOT/target}
DIST=${LSR_DIST:-$ROOT/dist}
VERSION=${LSR_VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)}
ARCH=$(uname -m)

PY_HOME=$(packaging/fetch-python.sh "$ARCH-unknown-linux-gnu" "$DIST/tools")
BUNDLE_FFMPEG=${LSR_BUNDLE_FFMPEG:-0}
FFMPEG_LIBS="libavformat.so.63 libavcodec.so.63 libavutil.so.61 libswscale.so.10"
FEATURES=""
if [ "$BUNDLE_FFMPEG" = "1" ]; then
    FF_HOME=$(packaging/ffmpeg/build-ffmpeg.sh linux "$TARGET/ffmpeg")
    for lib in $FFMPEG_LIBS; do
        [ -f "$FF_HOME/lib/$lib" ] || { echo "error: $FF_HOME/lib/$lib is missing (FFmpeg's library versions changed? update FFMPEG_LIBS)" >&2; exit 1; }
    done
    FEATURES="--features lsr-app/ffmpeg,lsr-cli/ffmpeg"
    export FFMPEG_DIR="$FF_HOME"
fi
if [ "${LSR_SKIP_BUILD:-}" != "1" ]; then
    # Linked against the bundled runtime and FFmpeg, found through the
    # rpaths below.
    # shellcheck disable=SC2086 # FEATURES is empty or two words
    PYO3_CONFIG_FILE="$PY_HOME/../pyo3-config.txt" \
        RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-Wl,-rpath,\$ORIGIN/../lib/lasair/python/lib -C link-arg=-Wl,-rpath,\$ORIGIN/../lib/lasair/ffmpeg" \
        cargo build --release -p lsr-app -p lsr-cli -p lsr-plugin-ndi $FEATURES
fi
REL="$TARGET/release"

APPDIR="$DIST/stage-linux/Lasair.AppDir"
rm -rf "$DIST/stage-linux"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/lasair" "$APPDIR/usr/lib/lasair"
cp "$REL/lasair-app" "$REL/lasair" "$APPDIR/usr/bin/"
# The NDI plugin, looked for beside the programs; it opens the NDI runtime
# the user installs (docs/ndi.md).
cp "$REL/liblsr_plugin_ndi.so" "$APPDIR/usr/bin/"
cp -R examples "$APPDIR/usr/share/lasair/examples"
cp -R packs "$APPDIR/usr/share/lasair/packs"
cp LICENSE-MIT LICENSE-APACHE "$APPDIR/usr/share/lasair/"
cp -R "$PY_HOME" "$APPDIR/usr/lib/lasair/python"
cp "$PY_HOME"/lib/python3.*/LICENSE.txt "$APPDIR/usr/share/lasair/Python-License.txt"
# FFmpeg's shared libraries under their sonames (libavcodec.so.63, ...),
# replaceable; every FFmpeg library a program needs must be one of them.
if [ "$BUNDLE_FFMPEG" = "1" ]; then
    mkdir -p "$APPDIR/usr/lib/lasair/ffmpeg"
    for lib in $FFMPEG_LIBS; do
        cp -L "$FF_HOME/lib/$lib" "$APPDIR/usr/lib/lasair/ffmpeg/$lib"
    done
    for bin in lasair-app lasair; do
        f="$APPDIR/usr/bin/$bin"
        objdump -p "$f" | grep -q 'NEEDED *libavcodec\.' ||
            { echo "error: $bin is not built with FFmpeg (LSR_SKIP_BUILD with other binaries?)" >&2; exit 1; }
        for dep in $(objdump -p "$f" | awk '$1 == "NEEDED" { print $2 }' | grep -E '^lib(av|sw|postproc)' || true); do
            [ -f "$APPDIR/usr/lib/lasair/ffmpeg/$dep" ] ||
                { echo "error: $bin needs $dep, which is not a bundled FFmpeg library" >&2; exit 1; }
        done
    done
    set -- "FFmpeg $(sed -n 's/^FFMPEG_VERSION=//p' packaging/ffmpeg/ffmpeg.env) (LGPL-2.1-or-later)" \
        "$FF_HOME/share/lasair/FFmpeg-NOTICE.txt"
else
    set --
fi
packaging/third-party-notices.sh "$ARCH-unknown-linux-gnu" "$APPDIR/usr/lib/lasair/python/bin/python3" \
    "$APPDIR/usr/share/lasair/THIRD-PARTY-NOTICES.txt" \
    "CPython (python-build-standalone runtime), PSF License" "$APPDIR/usr/share/lasair/Python-License.txt" \
    "$@"
# The AppImage is read-only: precompile so imports do not recompile each run.
"$APPDIR/usr/lib/lasair/python/bin/python3" -I -B -m compileall -f -q -j 0 \
    --invalidation-mode unchecked-hash "$APPDIR"/usr/lib/lasair/python/lib/python3.* > /dev/null
# The AI Host (source, lock, extras' pinned requirements), started by the
# supervisor with no setup; extras the user installs go to
# $XDG_DATA_HOME/lasair/ai-host.
packaging/stage-ai-host.sh "$APPDIR/usr/lib/lasair/ai-host" "$APPDIR/usr/lib/lasair/python/bin/python3"
cp packaging/icons/lasair.svg "$APPDIR/lasair.svg"
# appimagetool wants a raster .DirIcon; render one when rsvg-convert is there.
if command -v rsvg-convert >/dev/null; then
    rsvg-convert -w 256 -h 256 packaging/icons/lasair.svg -o "$APPDIR/lasair.png"
    rm "$APPDIR/lasair.svg"
    ln -sf lasair.png "$APPDIR/.DirIcon"
else
    ln -sf lasair.svg "$APPDIR/.DirIcon"
fi
cat > "$APPDIR/lasair.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Lasair
Comment=Real-time visual instrument
Exec=lasair-app %F
Icon=lasair
Categories=Graphics;AudioVideo;
Terminal=false
EOF
cat > "$APPDIR/AppRun" <<'EOF'
#!/bin/sh
# A CLI command as the first argument runs the CLI (Lasair.AppImage soak ...);
# anything else opens the app.
HERE=$(dirname "$(readlink -f "$0")")
case "${1:-}" in
    render|run|serve|soak|bench|bake|check|fmt|docs|registry|models|ai-host|batch|agent|cloud|comfy|kernel|diff|merge|merge-file|isf-import|export-show|verify-show)
        exec "$HERE/usr/bin/lasair" "$@" ;;
esac
exec "$HERE/usr/bin/lasair-app" "$@"
EOF
chmod +x "$APPDIR/AppRun"

# Downloads $2 to $1 once, then checks it against $3 on every run (so a
# cached copy that changed is refused); only a file that passes is used.
fetch_pinned() {
    if [ ! -f "$1" ]; then
        mkdir -p "$(dirname "$1")"
        curl -fsSL --retry 3 -o "$1.part" "$2"
        mv "$1.part" "$1"
    fi
    got=$(sha256sum "$1" | cut -d ' ' -f 1)
    if [ "$got" != "$3" ]; then
        rm -f "$1"
        echo "error: $(basename "$1") has SHA-256 $got, expected $3; refusing to use it" >&2
        exit 1
    fi
}

# appimagetool and the AppImage runtime it embeds at the head of the
# AppImage we ship, both from fixed releases, checked by SHA-256. Without
# --runtime-file, appimagetool 1.9.1 downloads the runtime from type2-runtime's
# moving `continuous` release (src/appimagetool_fetch_runtime.cpp); with it, it
# reads the file and fetches nothing (no -s/-u/-g: no signing or zsync). To
# move to newer releases: change the versions and take each architecture's
# hash from the release's asset digests (gh api
# repos/AppImage/<appimagetool|type2-runtime>/releases/tags/<tag>), or
# download the files and run sha256sum.
APPIMAGETOOL_VERSION=1.9.1
RUNTIME_RELEASE=20251108
case "$ARCH" in
    x86_64)
        TOOL_SHA=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
        RUNTIME_SHA=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d ;;
    aarch64)
        TOOL_SHA=f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158
        RUNTIME_SHA=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444 ;;
    *) echo "error: no pinned appimagetool or runtime for $ARCH" >&2; exit 1 ;;
esac
RUNTIME="$DIST/tools/type2-runtime-$RUNTIME_RELEASE-$ARCH"
fetch_pinned "$RUNTIME" \
    "https://github.com/AppImage/type2-runtime/releases/download/$RUNTIME_RELEASE/runtime-$ARCH" "$RUNTIME_SHA"
TOOL=${APPIMAGETOOL:-}
if [ -z "$TOOL" ]; then
    TOOL="$DIST/tools/appimagetool-$APPIMAGETOOL_VERSION-$ARCH.AppImage"
    fetch_pinned "$TOOL" \
        "https://github.com/AppImage/appimagetool/releases/download/$APPIMAGETOOL_VERSION/appimagetool-$ARCH.AppImage" "$TOOL_SHA"
    chmod +x "$TOOL"
fi
OUT="$DIST/Lasair-$VERSION-linux-$ARCH.AppImage"
# --appimage-extract-and-run: works without FUSE (CI containers).
ARCH=$ARCH "$TOOL" --appimage-extract-and-run --runtime-file "$RUNTIME" "$APPDIR" "$OUT"
rm -rf "$DIST/stage-linux"
sha256sum "$OUT"
echo "$OUT"
