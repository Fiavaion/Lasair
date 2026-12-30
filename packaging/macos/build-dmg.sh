#!/bin/sh
# Builds Lasair.app and a DMG (FR-H5). Unsigned (ad hoc) by default; signs,
# notarises and staples when the identity and credentials below are set.
# Never installs anything and never needs sudo. See docs/install.md.
#
# The app carries its own CPython (PRD A68): the pinned python-build-standalone
# runtime (packaging/python-runtime.env) in Contents/Resources/python. The
# release binaries are built against that runtime and find its libpython
# through an rpath; lsr-py starts it with that folder as its home. The AI
# Host's source sits beside it in Contents/Resources/ai-host
# (packaging/stage-ai-host.sh), so the supervisor starts it with no setup.
#
# FFmpeg (PRD A23): an LGPL build made from source by
# packaging/ffmpeg/build-ffmpeg.sh (cached in $CARGO_TARGET_DIR/ffmpeg), its
# four shared libraries in Contents/Frameworks, replaceable, found through
# the executables' rpath and nowhere else. The programs are built with the
# `ffmpeg` feature against it; never against Homebrew's FFmpeg (a GPL build).
# Contents/PlugIns has the NDI plugin (crates/lsr-plugin-ndi, PRD A122),
# which opens the NDI runtime the user installs: no NDI file is in the app
# (docs/ndi.md). The GPL Ableton Link plugin is never put here; it is a
# download of its own (packaging/link).
# Contents/Resources/THIRD-PARTY-NOTICES.txt carries every Rust crate's
# licence, CPython's, Syphon's and FFmpeg's (packaging/third-party-notices.sh;
# needs cargo-about, pinned in packaging/tools.env).
#
#   packaging/macos/build-dmg.sh            # release build, then dist/*.dmg
#
# Environment (all optional):
#   LSR_BUNDLE_FFMPEG=0       build without FFmpeg (only HAP and stills
#                             play; no .mov/.mp4 recording). Default 1
#   LSR_VERSION               version in Info.plist and the file name
#                             (default: the workspace version in Cargo.toml)
#   LSR_BUNDLE_ID             CFBundleIdentifier (default org.lasair.Lasair)
#   LSR_SKIP_BUILD=1          use the binaries already in the target folder
#                             (they must have been built against the bundled
#                             runtime: PYO3_CONFIG_FILE=$LSR_DIST/tools/
#                             python-<version>-<release>-<triple>/pyo3-config.txt,
#                             and against the bundled FFmpeg: FFMPEG_DIR=<the
#                             folder build-ffmpeg.sh prints>, --features
#                             lsr-app/ffmpeg,lsr-cli/ffmpeg)
#   CARGO_TARGET_DIR          as for cargo (default: target)
#   LSR_DIST                  output folder (default: dist)
#   LSR_MACOS_SIGN_IDENTITY   "Developer ID Application: Name (TEAMID)"; signs
#                             with the hardened runtime and a timestamp
#   LSR_NOTARY_PROFILE        a notarytool keychain profile
#                             (xcrun notarytool store-credentials), or:
#   LSR_NOTARY_APPLE_ID, LSR_NOTARY_TEAM_ID, LSR_NOTARY_PASSWORD
#                             Apple ID, team and app-specific password (CI)
set -eu

ROOT=$(cd "$(dirname "$0")/../.." && pwd)
cd "$ROOT"
TARGET=${CARGO_TARGET_DIR:-$ROOT/target}
DIST=${LSR_DIST:-$ROOT/dist}
VERSION=${LSR_VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)}
BUNDLE_ID=${LSR_BUNDLE_ID:-org.lasair.Lasair}
ARCH=$(uname -m)
IDENTITY=${LSR_MACOS_SIGN_IDENTITY:-}
case "$ARCH" in
    arm64) TRIPLE=aarch64-apple-darwin ;;
    *) TRIPLE=$ARCH-apple-darwin ;;
esac

# The bundled runtime, checked against its pinned SHA-256.
PY_HOME=$(packaging/fetch-python.sh "$TRIPLE" "$DIST/tools")
# The bundled FFmpeg, built once from its pinned source release.
BUNDLE_FFMPEG=${LSR_BUNDLE_FFMPEG:-1}
FFMPEG_LIBS="libavformat.63.dylib libavcodec.63.dylib libavutil.61.dylib libswscale.10.dylib"
if [ "$BUNDLE_FFMPEG" = "1" ]; then
    FF_HOME=$(packaging/ffmpeg/build-ffmpeg.sh macos "$TARGET/ffmpeg")
    for lib in $FFMPEG_LIBS; do
        [ -f "$FF_HOME/lib/$lib" ] || { echo "error: $FF_HOME/lib/$lib is missing (FFmpeg's library versions changed? update FFMPEG_LIBS)" >&2; exit 1; }
    done
fi
if [ "${LSR_SKIP_BUILD:-}" != "1" ]; then
    if [ "$BUNDLE_FFMPEG" = "1" ]; then
        FFMPEG_DIR="$FF_HOME" PYO3_CONFIG_FILE="$PY_HOME/../pyo3-config.txt" \
            cargo build --release -p lsr-app -p lsr-cli -p lsr-plugin-ndi --features lsr-app/ffmpeg,lsr-cli/ffmpeg
    else
        PYO3_CONFIG_FILE="$PY_HOME/../pyo3-config.txt" cargo build --release -p lsr-app -p lsr-cli -p lsr-plugin-ndi
    fi
fi
REL="$TARGET/release"
for bin in lasair-app lasair; do
    [ -x "$REL/$bin" ] || { echo "error: $REL/$bin is missing (build first)" >&2; exit 1; }
done
NDI_PLUGIN=liblsr_plugin_ndi.dylib
[ -f "$REL/$NDI_PLUGIN" ] || { echo "error: $REL/$NDI_PLUGIN is missing (build first)" >&2; exit 1; }
# The Syphon framework lsr-interop's build script made; loaded at run time
# from Contents/Frameworks (lsr_interop::syphon).
SYPHON=$(ls -dt "$REL"/build/lsr-interop-*/out/syphon-build/Release/Syphon.framework 2>/dev/null | head -n 1 || true)
[ -n "$SYPHON" ] || { echo "error: no Syphon.framework under $REL/build (build lsr-app first)" >&2; exit 1; }

STAGE="$DIST/stage-macos"
APP="$STAGE/Lasair.app"
rm -rf "$STAGE"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$APP/Contents/Frameworks" "$APP/Contents/PlugIns"

sed -e "s/@VERSION@/$VERSION/g" -e "s/@BUNDLE_ID@/$BUNDLE_ID/g" \
    packaging/macos/Info.plist.in > "$APP/Contents/Info.plist"
plutil -lint "$APP/Contents/Info.plist" > /dev/null
# The app and the CLI side by side, so `lasair run` finds the app.
cp "$REL/lasair-app" "$REL/lasair" "$APP/Contents/MacOS/"
cp -R "$SYPHON" "$APP/Contents/Frameworks/"
# The app opens the plugin by its path; the install name is cargo's build
# folder otherwise.
cp "$REL/$NDI_PLUGIN" "$APP/Contents/PlugIns/"
install_name_tool -id "@rpath/$NDI_PLUGIN" "$APP/Contents/PlugIns/$NDI_PLUGIN"
cp LICENSE-MIT LICENSE-APACHE "$APP/Contents/Resources/"
cp third-party/Syphon/License.txt "$APP/Contents/Resources/Syphon-License.txt"

# The Python runtime. Precompile the standard library (hash-checked .pyc that
# are never rewritten), so Python does not write __pycache__ into the signed
# bundle at run time.
PY="$APP/Contents/Resources/python"
cp -R "$PY_HOME" "$PY"
cp "$PY"/lib/python3.*/LICENSE.txt "$APP/Contents/Resources/Python-License.txt"
# -B and -f: the modules compileall itself imports would otherwise get
# timestamp .pyc first, which compileall then keeps, and Python rewrites.
"$PY/bin/python3" -I -B -m compileall -f -q -j 0 --invalidation-mode unchecked-hash "$PY"/lib/python3.* > /dev/null
# Each executable finds libpython (@rpath/libpython3.N.dylib) in the bundle.
for bin in lasair-app lasair; do
    install_name_tool -add_rpath @executable_path/../Resources/python/lib "$APP/Contents/MacOS/$bin"
    if otool -L "$APP/Contents/MacOS/$bin" | grep -E -q '/opt/homebrew|/usr/local|/Library/Frameworks/Python|Python.framework'; then
        echo "error: $bin links a Python outside the bundle (built against another PYO3_PYTHON?):" >&2
        otool -L "$APP/Contents/MacOS/$bin" >&2
        exit 1
    fi
    otool -L "$APP/Contents/MacOS/$bin" | grep -q '@rpath/libpython3' ||
        { echo "error: $bin does not link @rpath/libpython3" >&2; exit 1; }
done
# FFmpeg's libraries in Contents/Frameworks under their install names
# (@rpath/libavcodec.63.dylib, ...), found through the executables' rpath.
# Every FFmpeg library a program links must be one of these, and no rpath
# may point outside the bundle, so a system or Homebrew FFmpeg is never used.
if [ "$BUNDLE_FFMPEG" = "1" ]; then
    for lib in $FFMPEG_LIBS; do
        cp -L "$FF_HOME/lib/$lib" "$APP/Contents/Frameworks/$lib"
        chmod 644 "$APP/Contents/Frameworks/$lib"
    done
    for bin in lasair-app lasair; do
        f="$APP/Contents/MacOS/$bin"
        install_name_tool -add_rpath @executable_path/../Frameworks "$f"
        otool -L "$f" | grep -q '@rpath/libavcodec\.' ||
            { echo "error: $bin is not built with FFmpeg (LSR_SKIP_BUILD with other binaries?)" >&2; exit 1; }
        for dep in $(otool -L "$f" | awk 'NR > 1 { print $1 }' | grep -E 'lib(av|sw|postproc)[a-z]*\.' || true); do
            name=${dep#@rpath/}
            if [ "$name" = "$dep" ] || [ ! -f "$APP/Contents/Frameworks/$name" ]; then
                echo "error: $bin links $dep, which is not a bundled FFmpeg library" >&2
                exit 1
            fi
        done
        if otool -l "$f" | awk '/cmd LC_RPATH/ { getline; getline; print $2 }' | grep -v -E '^@(executable|loader)_path/' | grep -q .; then
            echo "error: $bin has an rpath outside the bundle:" >&2
            otool -l "$f" | awk '/cmd LC_RPATH/ { getline; getline; print "  " $2 }' >&2
            exit 1
        fi
    done
    set -- "FFmpeg $(sed -n 's/^FFMPEG_VERSION=//p' packaging/ffmpeg/ffmpeg.env) (LGPL-2.1-or-later)" \
        "$FF_HOME/share/lasair/FFmpeg-NOTICE.txt"
else
    set --
fi
# One notices file for everything the app carries.
packaging/third-party-notices.sh "$TRIPLE" "$PY/bin/python3" "$APP/Contents/Resources/THIRD-PARTY-NOTICES.txt" \
    "CPython (python-build-standalone runtime), PSF License" "$APP/Contents/Resources/Python-License.txt" \
    "Syphon-Framework (macOS), BSD-3-Clause" third-party/Syphon/License.txt \
    "$@"
# The AI Host (source, lock, extras' pinned requirements; precompiled), so
# the app starts its local host with no setup. Extras the user installs go
# to ~/Library/Application Support/Lasair/ai-host, never into the bundle.
packaging/stage-ai-host.sh "$APP/Contents/Resources/ai-host" "$PY/bin/python3"
cp -R examples "$APP/Contents/Resources/examples"
# The Packs the Palette offers (crates/lsr-app/src/palette.rs looks here).
cp -R packs "$APP/Contents/Resources/packs"
find "$APP/Contents/Resources/examples" -name .cache -type d -prune -exec rm -rf {} +

# Icon: the SVG rendered at every size iconutil wants.
ICONSET="$STAGE/Lasair.iconset"
mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
    sips -s format png -z $s $s packaging/icons/lasair.svg --out "$ICONSET/icon_${s}x${s}.png" > /dev/null
    d=$((s * 2))
    sips -s format png -z $d $d packaging/icons/lasair.svg --out "$ICONSET/icon_${s}x${s}@2x.png" > /dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/Lasair.icns"
rm -rf "$ICONSET"

# The runtime's Mach-O files (libpython, extension modules, the python3.N
# program), FFmpeg's libraries in Contents/Frameworks, the NDI plugin, and any in the AI Host
# folder (none today: it is source only), signed before the bundle that
# seals them. Syphon.framework is signed as a whole below.
MACHO="$STAGE/macho.txt"
find "$PY" "$APP/Contents/Resources/ai-host" "$APP/Contents/Frameworks" "$APP/Contents/PlugIns" -type f \( -name '*.dylib' -o -name '*.so' -o -perm -u+x \) \
    ! -path '*/Syphon.framework/*' -print | while IFS= read -r f; do
    if file -b "$f" | grep -q Mach-O; then printf '%s\n' "$f"; fi
done > "$MACHO"

# Sign inside out: the runtime, the framework, the executables, then the bundle.
if [ -n "$IDENTITY" ]; then
    echo "signing with $IDENTITY"
    while IFS= read -r f; do
        codesign --force --timestamp --options runtime \
            --entitlements packaging/macos/entitlements.plist --sign "$IDENTITY" "$f"
    done < "$MACHO"
    codesign --force --timestamp --options runtime --sign "$IDENTITY" "$APP/Contents/Frameworks/Syphon.framework"
    for bin in lasair lasair-app; do
        codesign --force --timestamp --options runtime \
            --entitlements packaging/macos/entitlements.plist \
            --sign "$IDENTITY" "$APP/Contents/MacOS/$bin"
    done
    codesign --force --timestamp --options runtime \
        --entitlements packaging/macos/entitlements.plist \
        --sign "$IDENTITY" "$APP"
else
    echo "no LSR_MACOS_SIGN_IDENTITY: ad hoc signature (Gatekeeper will ask; see docs/install.md)"
    while IFS= read -r f; do codesign --force --sign - "$f"; done < "$MACHO"
    codesign --force --sign - "$APP/Contents/Frameworks/Syphon.framework"
    codesign --force --sign - "$APP/Contents/MacOS/lasair"
    codesign --force --sign - "$APP/Contents/MacOS/lasair-app"
    codesign --force --sign - "$APP"
fi
rm "$MACHO"
codesign --verify --deep --strict --verbose=1 "$APP"

# The disk image: the app, a link to /Applications, the examples.
ln -s /Applications "$STAGE/Applications"
cp -R "$APP/Contents/Resources/examples" "$STAGE/Examples"
DMG="$DIST/Lasair-$VERSION-macos-$ARCH.dmg"
rm -f "$DMG"
hdiutil create -quiet -volname "Lasair $VERSION" -srcfolder "$STAGE" -ov -format UDZO "$DMG"

if [ -n "$IDENTITY" ]; then
    codesign --force --timestamp --sign "$IDENTITY" "$DMG"
    NOTARY=""
    if [ -n "${LSR_NOTARY_PROFILE:-}" ]; then
        NOTARY="--keychain-profile $LSR_NOTARY_PROFILE"
    elif [ -n "${LSR_NOTARY_APPLE_ID:-}" ]; then
        NOTARY="--apple-id $LSR_NOTARY_APPLE_ID --team-id ${LSR_NOTARY_TEAM_ID:?} --password ${LSR_NOTARY_PASSWORD:?}"
    fi
    if [ -n "$NOTARY" ]; then
        echo "notarising (this waits for Apple)"
        # shellcheck disable=SC2086 # NOTARY holds several arguments
        xcrun notarytool submit "$DMG" $NOTARY --wait
        xcrun stapler staple "$DMG"
        xcrun stapler validate "$DMG"
    else
        echo "signed but not notarised: set LSR_NOTARY_PROFILE or LSR_NOTARY_APPLE_ID/TEAM_ID/PASSWORD"
    fi
fi
rm -rf "$STAGE"
shasum -a 256 "$DMG"
echo "$DMG"
