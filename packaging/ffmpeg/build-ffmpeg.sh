#!/bin/sh
# Builds the FFmpeg the installers bundle (PRD A23) from FFmpeg's own source
# release, pinned with its SHA-256 in packaging/ffmpeg/ffmpeg.env, and prints
# the install prefix (include/, lib/, bin/ on Windows, and
# share/lasair/FFmpeg-NOTICE.txt). An LGPL build: configured without
# --enable-gpl, --enable-nonfree and --enable-version3 (so LGPL-2.1-or-later),
# shared libraries only, and only the components Lasair's shims use
# (crates/lsr-io/src/video/ffmpeg_shim.c decodes, ffmpeg_encode.c encodes):
#
#   protocol  file              local files only (both shims whitelist "file")
#   demuxers  mov               .mov .mp4 .m4v (and HAP-in-MOV is native anyway)
#             matroska          .mkv .webm
#             avi, gif          .avi .gif
#   decoders  h264 hevc prores  the common camera, phone and editing codecs
#             vp8 vp9 av1       web video (.webm); av1 decodes through the
#                               platform's hardware only (no software AV1)
#             mpeg4 mpeg2video  older camera and DVD-era files
#             mjpeg dnxhd qtrle rawvideo gif
#                               intermediate and screen-capture codecs
#   parsers   for the decoders above (stream info in mkv/avi, raw streams)
#   bsf       extract_extradata (libavformat's stream probing)
#   muxers    mov mp4           what `lasair render` and the app record write
#   encoders  prores_ks         ProRes .mov on every platform (LGPL, native)
#             macOS:   h264_videotoolbox hevc_videotoolbox
#             Windows: h264_nvenc hevc_nvenc h264_mf hevc_mf
#             Linux:   h264_nvenc hevc_nvenc
#                               the platform hardware encoders record.rs asks
#                               for; never libx264/libx265 (GPL)
#   hwaccels  macOS VideoToolbox; Windows D3D11VA and DXVA2 (the shim's
#             hardware decode list; software decode is the fallback). Linux:
#             none (VAAPI would make libavutil need libva on every machine)
#   libraries avcodec avformat avutil swscale (crates/lsr-io/build.rs);
#             no avdevice, avfilter, swresample, programs or network
#
#   packaging/ffmpeg/build-ffmpeg.sh <macos|windows|linux> <cache-folder>
#
# The build is kept in <cache-folder> and reused while this script, the pins
# and the target are unchanged. macOS: needs Xcode's command line tools;
# the libraries' install names are @rpath/..., so they load only from where
# the app's rpath points (Contents/Frameworks). Windows: runs in MSYS2's
# bash (make, diffutils, pkgconf, nasm from pacman) with MSVC's cl.exe and
# link.exe on PATH (a VS developer environment, MSYS2_PATH_TYPE=inherit);
# build-msi.ps1 arranges both. Linux: needs a C compiler, make, nasm and
# pkg-config. Never installs anything outside the cache folder.
#
# Builds for this machine's CPU. Environment (optional):
#   MACOSX_DEPLOYMENT_TARGET      macOS floor (default 13.0, as Info.plist.in)
set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=ffmpeg.env
. "$HERE/ffmpeg.env"
OS=${1:?usage: build-ffmpeg.sh <macos|windows|linux> <cache-folder>}
CACHE=${2:?usage: build-ffmpeg.sh <macos|windows|linux> <cache-folder>}
ARCH=$(uname -m)
mkdir -p "$CACHE"
CACHE=$(cd "$CACHE" && pwd)

sha256() {
    if command -v sha256sum > /dev/null 2>&1; then
        sha256sum "$1" | cut -d ' ' -f 1
    else
        shasum -a 256 "$1" | cut -d ' ' -f 1
    fi
}

# Downloads $2 to $1 once, then checks it against $3 on every run.
fetch() {
    if [ ! -f "$1" ]; then
        echo "downloading $(basename "$1")" >&2
        curl -fsSL --retry 3 -o "$1.part" "$2"
        mv "$1.part" "$1"
    fi
    got=$(sha256 "$1")
    if [ "$got" != "$3" ]; then
        rm -f "$1"
        echo "error: $(basename "$1") has SHA-256 $got, expected $3 (packaging/ffmpeg/ffmpeg.env)" >&2
        exit 1
    fi
}

COMMON="--disable-everything --disable-autodetect --disable-programs --disable-doc
 --disable-debug --enable-shared --disable-static
 --disable-avdevice --disable-avfilter --disable-swresample --disable-network
 --enable-protocol=file
 --enable-demuxer=mov,matroska,avi,gif
 --enable-muxer=mov,mp4
 --enable-decoder=h264,hevc,prores,vp8,vp9,av1,mpeg4,mpeg2video,mjpeg,dnxhd,qtrle,rawvideo,gif
 --enable-parser=h264,hevc,vp8,vp9,av1,mpeg4video,mpegvideo,mjpeg,dnxhd
 --enable-bsf=extract_extradata
 --enable-encoder=prores_ks"
NV=""
case "$OS" in
    macos)
        DEPLOY=${MACOSX_DEPLOYMENT_TARGET:-13.0}
        PLATFORM="--cc=clang --enable-pthreads --install-name-dir=@rpath
 --extra-cflags=-mmacosx-version-min=$DEPLOY --extra-ldflags=-mmacosx-version-min=$DEPLOY
 --enable-videotoolbox
 --enable-encoder=h264_videotoolbox,hevc_videotoolbox
 --enable-hwaccel=h264_videotoolbox,hevc_videotoolbox,prores_videotoolbox,vp9_videotoolbox,av1_videotoolbox,mpeg2_videotoolbox,mpeg4_videotoolbox"
        ;;
    windows)
        NV=1
        PLATFORM="--toolchain=msvc --target-os=win64 --arch=x86_64 --enable-w32threads
 --enable-d3d11va --enable-dxva2 --enable-mediafoundation --enable-ffnvcodec --enable-nvenc
 --enable-encoder=h264_nvenc,hevc_nvenc,h264_mf,hevc_mf
 --enable-hwaccel=h264_d3d11va,h264_d3d11va2,hevc_d3d11va,hevc_d3d11va2,vp9_d3d11va,vp9_d3d11va2,av1_d3d11va,av1_d3d11va2,mpeg2_d3d11va,mpeg2_d3d11va2,h264_dxva2,hevc_dxva2,vp9_dxva2,av1_dxva2,mpeg2_dxva2"
        ;;
    linux)
        NV=1
        PLATFORM="--enable-pthreads --enable-ffnvcodec --enable-nvenc
 --enable-encoder=h264_nvenc,hevc_nvenc"
        ;;
    *) echo "error: unknown target $OS (macos, windows or linux)" >&2; exit 1 ;;
esac
# shellcheck disable=SC2086 # word-split into one line
FLAGS=$(printf '%s ' $COMMON $PLATFORM | sed 's/ $//')

# The cache key: the pins, the flags and this script.
KEY=$( (cat "$HERE/ffmpeg.env" "$0"; printf '%s %s %s\n' "$OS" "$ARCH" "$FLAGS") | if command -v sha256sum > /dev/null 2>&1; then sha256sum; else shasum -a 256; fi | cut -c 1-12)
PREFIX="$CACHE/ffmpeg-$FFMPEG_VERSION-$OS-$ARCH-$KEY"
if [ -f "$PREFIX/.done" ]; then
    echo "$PREFIX"
    exit 0
fi

SRC_TAR="$CACHE/ffmpeg-$FFMPEG_VERSION.tar.xz"
fetch "$SRC_TAR" "https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz" "$FFMPEG_SHA256"
WORK="$CACHE/work-$OS-$ARCH"
rm -rf "$WORK" "$PREFIX"
mkdir -p "$WORK"
tar -xJf "$SRC_TAR" -C "$WORK"

# pkg-config sees only what is built here (the NVIDIA headers), never the
# system's or Homebrew's libraries; nor does the compiler's search path.
mkdir -p "$WORK/pc"
PKG_CONFIG_PATH=
PKG_CONFIG_LIBDIR="$WORK/pc"
export PKG_CONFIG_PATH PKG_CONFIG_LIBDIR
unset CPATH C_INCLUDE_PATH LIBRARY_PATH DYLD_LIBRARY_PATH 2> /dev/null || true
if [ -n "$NV" ]; then
    NV_TAR="$CACHE/nv-codec-headers-$NVCODEC_VERSION.tar.gz"
    fetch "$NV_TAR" "https://github.com/FFmpeg/nv-codec-headers/releases/download/n$NVCODEC_VERSION/nv-codec-headers-$NVCODEC_VERSION.tar.gz" "$NVCODEC_SHA256"
    tar -xzf "$NV_TAR" -C "$WORK"
    make -C "$WORK/nv-codec-headers-$NVCODEC_VERSION" PREFIX="$WORK/nv" install > /dev/null
    cp "$WORK/nv/lib/pkgconfig/ffnvcodec.pc" "$WORK/pc/"
fi

echo "configuring FFmpeg $FFMPEG_VERSION: $FLAGS" >&2
(
    cd "$WORK/ffmpeg-$FFMPEG_VERSION"
    # A fixed prefix, installed through DESTDIR: the configure line is
    # embedded in the libraries, and must not carry this machine's paths.
    # shellcheck disable=SC2086 # FLAGS holds the configure arguments
    eval ./configure --prefix=/ffmpeg $FLAGS > "$WORK/configure.log" 2>&1 ||
        { tail -n 40 "$WORK/configure.log" >&2; tail -n 40 ffbuild/config.log >&2; exit 1; }
    # The licence configure settled on: refuse anything but LGPL 2.1.
    grep -q '^#define FFMPEG_LICENSE "LGPL version 2.1 or later"' config.h ||
        { echo "error: FFmpeg was not configured as LGPL 2.1 or later" >&2; exit 1; }
    JOBS=$(getconf _NPROCESSORS_ONLN 2> /dev/null || echo 4)
    make -j "$JOBS" > "$WORK/build.log" 2>&1 || { tail -n 40 "$WORK/build.log" >&2; exit 1; }
    make install DESTDIR="$WORK/dest" > /dev/null
)
mv "$WORK/dest/ffmpeg" "$PREFIX"

# What the notices carry: version, source, the configure line and the
# licence; on Windows and Linux also the NVIDIA headers' MIT notice.
SRC="$WORK/ffmpeg-$FFMPEG_VERSION"
mkdir -p "$PREFIX/share/lasair"
printf -- '--prefix=/ffmpeg %s\n' "$FLAGS" > "$PREFIX/share/lasair/ffmpeg-configure.txt"
{
    cat << EOF
FFmpeg $FFMPEG_VERSION (https://ffmpeg.org), licensed under the GNU Lesser
General Public License version 2.1 or later (full text below). Lasair links
FFmpeg's libavcodec, libavformat, libavutil and libswscale dynamically; they
ship as separate shared libraries beside the Lasair programs, and you may
replace them with your own build of the same major version (see
docs/install.md in Lasair's source, "Replacing FFmpeg").

Source: these libraries are built, unmodified, from FFmpeg's release
https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz
(SHA-256 $FFMPEG_SHA256). The script that built them and the configure
line below are in Lasair's repository, in packaging/ffmpeg/ at the tag of
the Lasair release this file came with (https://github.com/fiavaion/lasair/tags).
For three years from the date you received this copy, The Lasair
Contributors will also give anyone who asks a copy of that FFmpeg source on
a physical medium for no more than the cost of providing it: open an issue
at https://github.com/fiavaion/lasair/issues.

Configured with:
  ./configure --prefix=/ffmpeg $FLAGS
EOF
    if [ -n "$NV" ]; then
        printf '\nThe NVENC encoders are compiled from NVIDIA'"'"'s codec headers\n'
        printf '(nv-codec-headers %s, https://github.com/FFmpeg/nv-codec-headers),\n' "$NVCODEC_VERSION"
        printf 'under this notice:\n\n'
        sed -n '2,25p' "$WORK/nv-codec-headers-$NVCODEC_VERSION/include/ffnvcodec/nvEncodeAPI.h" | sed 's/^ \* \{0,1\}//'
    fi
    printf '\n'
    cat "$SRC/COPYING.LGPLv2.1"
} > "$PREFIX/share/lasair/FFmpeg-NOTICE.txt"
rm -rf "$WORK"
touch "$PREFIX/.done"
echo "$PREFIX"
