# Third-party notices

Licence texts of third-party code that Lasair builds from source and links
or loads at run time. Binary distributions must include these notices.

Every installer carries them in one generated file, `THIRD-PARTY-NOTICES.txt`
(see `docs/install.md`, "Licences and third-party notices"): the Rust crates
linked into the programs for that platform, each with its licence text
(cargo-about with `about.toml`, pinned in `packaging/tools.env`, rendered by
`packaging/third-party-notices.py` with `packaging/notices-copyright.toml`),
then the components below.

| Directory | Component | Source | Licence |
|---|---|---|---|
| `Syphon/` | Syphon-Framework, commit `f4761677a45b8034a3c2069ec0f3d2553da81fba` (macOS) | <https://github.com/Syphon/Syphon-Framework>, fetched and built by `crates/lsr-interop/build.rs` | BSD-3-Clause |

Components whose licence text comes with their own download, so it is not
kept here:

| Component | Source | Licence | In the installers |
|---|---|---|---|
| CPython 3.13 (python-build-standalone) | pinned in `packaging/python-runtime.env` | PSF License (the runtime's `LICENSE.txt`, shipped as `Python-License.txt`) | all |
| FFmpeg 9.0.2: libavcodec, libavformat, libavutil, libswscale, shared | <https://ffmpeg.org/releases/>, pinned with its SHA-256 in `packaging/ffmpeg/ffmpeg.env`, built unmodified by `packaging/ffmpeg/build-ffmpeg.sh` | LGPL-2.1-or-later (no `--enable-gpl`, `--enable-nonfree` or `--enable-version3`); `COPYING.LGPLv2.1` from the source release | macOS by default; Windows and Linux with `LSR_BUNDLE_FFMPEG=1` |
| nv-codec-headers 12.1.14.1 (header-only, compiled into the Windows and Linux FFmpeg for NVENC) | <https://github.com/FFmpeg/nv-codec-headers>, pinned in `packaging/ffmpeg/ffmpeg.env` | MIT (NVIDIA) | Windows and Linux with `LSR_BUNDLE_FFMPEG=1` |

The FFmpeg configure line is recorded in `packaging/ffmpeg/build-ffmpeg.sh`
(the `COMMON` and per-platform flags), and each build writes it into the
notices with the source link and a written offer. On macOS it is:

```
--prefix=/ffmpeg --disable-everything --disable-autodetect --disable-programs --disable-doc
--disable-debug --enable-shared --disable-static --disable-avdevice --disable-avfilter
--disable-swresample --disable-network --enable-protocol=file
--enable-demuxer=mov,matroska,avi,gif --enable-muxer=mov,mp4
--enable-decoder=h264,hevc,prores,vp8,vp9,av1,mpeg4,mpeg2video,mjpeg,dnxhd,qtrle,rawvideo,gif
--enable-parser=h264,hevc,vp8,vp9,av1,mpeg4video,mpegvideo,mjpeg,dnxhd
--enable-bsf=extract_extradata --enable-encoder=prores_ks --cc=clang --enable-pthreads
--install-name-dir=@rpath --extra-cflags=-mmacosx-version-min=13.0
--extra-ldflags=-mmacosx-version-min=13.0 --enable-videotoolbox
--enable-encoder=h264_videotoolbox,hevc_videotoolbox
--enable-hwaccel=h264_videotoolbox,hevc_videotoolbox,prores_videotoolbox,vp9_videotoolbox,av1_videotoolbox,mpeg2_videotoolbox,mpeg4_videotoolbox
```
