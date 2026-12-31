/*
 * A small, stable C interface over FFmpeg for Lasair's video input (PRD A23).
 *
 * Compiled against whatever FFmpeg headers are installed (6.x to 8.x) and
 * linked to FFmpeg's shared libraries, so the libraries stay replaceable
 * (LGPL) and no struct layout is written by hand on the Rust side.
 *
 * One handle decodes one video stream. Opening scans the stream's packets
 * (no decoding) to learn every frame's presentation time and the keyframes,
 * so frames can be addressed by index: sequential requests decode forward,
 * others seek to the nearest keyframe before the target. Frames come out
 * as straight RGBA8, converted with the stream's colour matrix and range,
 * or as RGBA with 16 bits a channel (little-endian, 0 to 65535) when the
 * stream has more than 8 and the caller asked, or the stream is HDR.
 * Hardware decoding (VideoToolbox, D3D11VA, VAAPI) is used when the
 * platform and codec support it; frames are copied back to the CPU.
 *
 * Not thread-safe: one thread per handle.
 */

#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/hwcontext.h>
#include <libavutil/imgutils.h>
#include <libavutil/opt.h>
#include <libavutil/pixdesc.h>
#include <libswscale/swscale.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct lsr_video {
    AVFormatContext *fmt;
    AVCodecContext *dec;
    AVBufferRef *hw_device;
    enum AVPixelFormat hw_format;
    int stream;
    AVPacket *pkt;
    AVFrame *frame;
    AVFrame *sw_frame;
    struct SwsContext *sws;
    /* What `sws` converts from. */
    int sws_w, sws_h, sws_fmt, sws_cs, sws_full;
    /* The value white comes out with in a deep frame. */
    int white;
    /* Presentation times (stream time base), sorted, and keyframe flags. */
    int64_t *pts;
    uint8_t *key;
    int64_t count;
    double *times;
    /* Index of the frame the decoder will deliver next, or -1 after a seek. */
    int64_t next;
    /* Output size, fixed at open: frames of another size are scaled to it. */
    int width, height;
    int eof;
    /* Frames come out with 16 bits a channel. */
    int deep;
    /* 0 SDR, 1 PQ (SMPTE ST 2084), 2 HLG. */
    int transfer;
    /* Describes the caller's buffer to swscale. */
    AVFrame *out;
    char codec[128];
    char hw_name[32];
} lsr_video;

static void set_err(char *err, int len, const char *what, int code) {
    if (!err || len <= 0) return;
    if (code < 0) {
        char buf[AV_ERROR_MAX_STRING_SIZE] = {0};
        av_strerror(code, buf, sizeof buf);
        snprintf(err, (size_t)len, "%s: %s", what, buf);
    } else {
        snprintf(err, (size_t)len, "%s", what);
    }
}

static int cmp_i64(const void *a, const void *b) {
    int64_t x = *(const int64_t *)a, y = *(const int64_t *)b;
    return (x > y) - (x < y);
}

static enum AVPixelFormat pick_hw_format(AVCodecContext *ctx, const enum AVPixelFormat *fmts) {
    lsr_video *v = (lsr_video *)ctx->opaque;
    for (const enum AVPixelFormat *p = fmts; *p != AV_PIX_FMT_NONE; p++) {
        if (*p == v->hw_format) return *p;
    }
    /* The hardware cannot decode this stream: fall back to software. */
    v->hw_name[0] = 0;
    for (const enum AVPixelFormat *p = fmts; *p != AV_PIX_FMT_NONE; p++) {
        const AVPixFmtDescriptor *d = av_pix_fmt_desc_get(*p);
        if (d && !(d->flags & AV_PIX_FMT_FLAG_HWACCEL)) return *p;
    }
    return AV_PIX_FMT_NONE;
}

static void try_hardware(lsr_video *v, const AVCodec *codec) {
    const enum AVHWDeviceType wanted[] = {
#if defined(__APPLE__)
        AV_HWDEVICE_TYPE_VIDEOTOOLBOX,
#elif defined(_WIN32)
        AV_HWDEVICE_TYPE_D3D11VA,
        AV_HWDEVICE_TYPE_DXVA2,
#else
        AV_HWDEVICE_TYPE_VAAPI,
#endif
        AV_HWDEVICE_TYPE_NONE,
    };
    for (int w = 0; wanted[w] != AV_HWDEVICE_TYPE_NONE; w++) {
        for (int i = 0;; i++) {
            const AVCodecHWConfig *cfg = avcodec_get_hw_config(codec, i);
            if (!cfg) break;
            if (!(cfg->methods & AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX) ||
                cfg->device_type != wanted[w])
                continue;
            AVBufferRef *dev = NULL;
            if (av_hwdevice_ctx_create(&dev, wanted[w], NULL, NULL, 0) < 0) break;
            v->hw_device = dev;
            v->hw_format = cfg->pix_fmt;
            v->dec->hw_device_ctx = av_buffer_ref(dev);
            v->dec->opaque = v;
            v->dec->get_format = pick_hw_format;
            snprintf(v->hw_name, sizeof v->hw_name, "%s", av_hwdevice_get_type_name(wanted[w]));
            return;
        }
    }
}

void lsr_video_close(lsr_video *v) {
    if (!v) return;
    sws_freeContext(v->sws);
    av_frame_free(&v->frame);
    av_frame_free(&v->sw_frame);
    av_frame_free(&v->out);
    av_packet_free(&v->pkt);
    avcodec_free_context(&v->dec);
    av_buffer_unref(&v->hw_device);
    avformat_close_input(&v->fmt);
    free(v->pts);
    free(v->key);
    free(v->times);
    free(v);
}

/* Records every packet's time and keyframe flag, then rewinds. */
static int scan(lsr_video *v, char *err, int errlen) {
    int64_t cap = 256;
    v->pts = malloc((size_t)cap * sizeof *v->pts);
    v->key = malloc((size_t)cap);
    if (!v->pts || !v->key) {
        set_err(err, errlen, "out of memory", 0);
        return -1;
    }
    int r;
    while ((r = av_read_frame(v->fmt, v->pkt)) >= 0) {
        if (v->pkt->stream_index == v->stream) {
            int64_t t = v->pkt->pts != AV_NOPTS_VALUE ? v->pkt->pts : v->pkt->dts;
            if (t != AV_NOPTS_VALUE) {
                if (v->count == cap) {
                    cap *= 2;
                    int64_t *p = realloc(v->pts, (size_t)cap * sizeof *p);
                    if (p) v->pts = p;
                    uint8_t *k = p ? realloc(v->key, (size_t)cap) : NULL;
                    if (k) v->key = k;
                    if (!p || !k) {
                        set_err(err, errlen, "out of memory", 0);
                        av_packet_unref(v->pkt);
                        return -1;
                    }
                }
                v->pts[v->count] = t;
                v->key[v->count] = (v->pkt->flags & AV_PKT_FLAG_KEY) ? 1 : 0;
                v->count++;
            }
        }
        av_packet_unref(v->pkt);
    }
    if (r != AVERROR_EOF) {
        set_err(err, errlen, "reading packets", r);
        return -1;
    }
    if (v->count == 0) {
        set_err(err, errlen, "the video stream has no frames", 0);
        return -1;
    }
    /* Sort (pts, key) pairs by pts: decode order becomes display order. */
    int64_t *pairs = malloc((size_t)v->count * 2 * sizeof *pairs);
    if (!pairs) {
        set_err(err, errlen, "out of memory", 0);
        return -1;
    }
    for (int64_t i = 0; i < v->count; i++) {
        pairs[2 * i] = v->pts[i];
        pairs[2 * i + 1] = v->key[i];
    }
    qsort(pairs, (size_t)v->count, 2 * sizeof *pairs, cmp_i64);
    AVStream *st = v->fmt->streams[v->stream];
    v->times = malloc((size_t)v->count * sizeof *v->times);
    if (!v->times) {
        free(pairs);
        set_err(err, errlen, "out of memory", 0);
        return -1;
    }
    int64_t start = pairs[0];
    for (int64_t i = 0; i < v->count; i++) {
        v->pts[i] = pairs[2 * i];
        v->key[i] = (uint8_t)pairs[2 * i + 1];
        v->times[i] = (double)(v->pts[i] - start) * av_q2d(st->time_base);
    }
    v->key[0] = 1;
    free(pairs);
    r = av_seek_frame(v->fmt, v->stream, v->pts[0], AVSEEK_FLAG_BACKWARD);
    if (r < 0) {
        set_err(err, errlen, "rewinding", r);
        return -1;
    }
    v->next = 0;
    return 0;
}

/* Whether the stream has more than 8 bits a channel. */
static int more_than_8_bits(const AVCodecParameters *par) {
    const AVPixFmtDescriptor *d = av_pix_fmt_desc_get((enum AVPixelFormat)par->format);
    return d ? d->comp[0].depth > 8 : par->bits_per_raw_sample > 8;
}

/* With `deep`, a stream of more than 8 bits a channel comes out with 16
 * (an HDR one always does: its curve needs them). */
lsr_video *lsr_video_open(const char *path, int hardware, int deep, char *err, int errlen) {
    /* Errors come back as messages; FFmpeg's own log stays quiet. */
    av_log_set_level(AV_LOG_FATAL);
    lsr_video *v = calloc(1, sizeof *v);
    if (!v) {
        set_err(err, errlen, "out of memory", 0);
        return NULL;
    }
    v->hw_format = AV_PIX_FMT_NONE;
    v->sws_fmt = AV_PIX_FMT_NONE;
    v->white = 65535;
    /* Local files only: a path such as `http://...`, `concat:...` or
     * `subfile:...` must not make FFmpeg fetch or read anything else.
     * Nested opens (an HLS playlist's segments, say) inherit the list. */
    AVDictionary *opts = NULL;
    int r = av_dict_set(&opts, "protocol_whitelist", "file", 0);
    if (r >= 0) {
        r = avformat_open_input(&v->fmt, path, NULL, &opts);
    }
    av_dict_free(&opts);
    if (r < 0) {
        set_err(err, errlen, "opening", r);
        goto fail;
    }
    r = avformat_find_stream_info(v->fmt, NULL);
    if (r < 0) {
        set_err(err, errlen, "reading stream info", r);
        goto fail;
    }
    const AVCodec *codec = NULL;
    r = av_find_best_stream(v->fmt, AVMEDIA_TYPE_VIDEO, -1, -1, &codec, 0);
    if (r < 0) {
        set_err(err, errlen, r == AVERROR_DECODER_NOT_FOUND ? "no decoder for this video"
                                                              : "no video stream",
                0);
        goto fail;
    }
    v->stream = r;
    AVStream *st = v->fmt->streams[v->stream];
    for (unsigned i = 0; i < v->fmt->nb_streams; i++) {
        if ((int)i != v->stream) v->fmt->streams[i]->discard = AVDISCARD_ALL;
    }
    v->dec = avcodec_alloc_context3(codec);
    v->pkt = av_packet_alloc();
    v->frame = av_frame_alloc();
    v->sw_frame = av_frame_alloc();
    v->out = av_frame_alloc();
    if (!v->dec || !v->pkt || !v->frame || !v->sw_frame || !v->out) {
        set_err(err, errlen, "out of memory", 0);
        goto fail;
    }
    r = avcodec_parameters_to_context(v->dec, st->codecpar);
    if (r < 0) {
        set_err(err, errlen, "decoder parameters", r);
        goto fail;
    }
    if (st->codecpar->color_trc == AVCOL_TRC_SMPTE2084) v->transfer = 1;
    if (st->codecpar->color_trc == AVCOL_TRC_ARIB_STD_B67) v->transfer = 2;
    v->deep = (deep || v->transfer) && more_than_8_bits(st->codecpar);
    v->dec->thread_count = 0;
    v->dec->pkt_timebase = st->time_base;
    if (hardware) try_hardware(v, codec);
    r = avcodec_open2(v->dec, codec, NULL);
    if (r < 0 && v->hw_device) {
        /* Hardware set-up failed late: retry in software. */
        avcodec_free_context(&v->dec);
        av_buffer_unref(&v->hw_device);
        v->hw_name[0] = 0;
        v->dec = avcodec_alloc_context3(codec);
        if (v->dec && avcodec_parameters_to_context(v->dec, st->codecpar) >= 0) {
            v->dec->thread_count = 0;
            v->dec->pkt_timebase = st->time_base;
            r = avcodec_open2(v->dec, codec, NULL);
        }
    }
    if (r < 0) {
        set_err(err, errlen, "opening the decoder", r);
        goto fail;
    }
    v->width = v->dec->width;
    v->height = v->dec->height;
    if (v->width <= 0 || v->height <= 0 || v->width > 16384 || v->height > 16384) {
        set_err(err, errlen, "the video has no usable size", 0);
        goto fail;
    }
    snprintf(v->codec, sizeof v->codec, "%s", codec->long_name ? codec->long_name : codec->name);
    if (scan(v, err, errlen) < 0) goto fail;
    return v;
fail:
    lsr_video_close(v);
    return NULL;
}

void lsr_video_info(const lsr_video *v, int *width, int *height, int64_t *frames,
                    const double **times, const char **codec, const char **hw, int *deep,
                    int *transfer) {
    *width = v->width;
    *height = v->height;
    *frames = v->count;
    *times = v->times;
    *codec = v->codec;
    *hw = v->hw_name;
    *deep = v->deep;
    *transfer = v->transfer;
}

static int64_t index_of(const lsr_video *v, int64_t t) {
    int64_t lo = 0, hi = v->count - 1;
    while (lo < hi) {
        int64_t mid = (lo + hi + 1) / 2;
        if (v->pts[mid] <= t)
            lo = mid;
        else
            hi = mid - 1;
    }
    return lo;
}

/* The frames' memory is the caller's: nothing to free. */
static void keep(void *opaque, uint8_t *data) {
    (void)opaque;
    (void)data;
}

/* A conversion from YUV (or RGB) `src` with matrix `cs` to full-range RGBA
 * `dst`, on every core: swscale works in slices with its frame interface.
 * One thread is too slow for 4K at 30 frames a second. */
static struct SwsContext *make_sws(int sw, int sh, enum AVPixelFormat src, int cs, int full,
                                   int w, int h, enum AVPixelFormat dst) {
    struct SwsContext *sws = sws_alloc_context();
    if (!sws) return NULL;
    av_opt_set_int(sws, "srcw", sw, 0);
    av_opt_set_int(sws, "srch", sh, 0);
    av_opt_set_int(sws, "src_format", src, 0);
    av_opt_set_int(sws, "dstw", w, 0);
    av_opt_set_int(sws, "dsth", h, 0);
    av_opt_set_int(sws, "dst_format", dst, 0);
    av_opt_set_int(sws, "sws_flags", SWS_BICUBIC, 0);
    /* One slice for each core, but not from NV12 or NV21 (8-bit frames from
     * hardware): on ARM their fast path to RGBA writes two rows at a time and
     * does not tell the slicer, so a slice of odd height would end one row
     * past its part, the last one past the frame. That path is fast enough
     * on one core. */
    int one = src == AV_PIX_FMT_NV12 || src == AV_PIX_FMT_NV21;
    av_opt_set_int(sws, "threads", one, 0);
    if (sws_init_context(sws, NULL, NULL) < 0) {
        sws_freeContext(sws);
        return NULL;
    }
    /* After the threads' own contexts exist, or it does not reach them. */
    sws_setColorspaceDetails(sws, sws_getCoefficients(cs), full, sws_getCoefficients(cs), 1, 0,
                             1 << 16, 1 << 16);
    return sws;
}

/* FFmpeg 8 and later take the matrix and range from the frames. The curve
 * and primaries say the same on both sides, so they are kept. */
static void describe(AVFrame *yuv, int cs, int full, AVFrame *rgb) {
    yuv->colorspace = (enum AVColorSpace)cs;
    yuv->color_range = full ? AVCOL_RANGE_JPEG : AVCOL_RANGE_MPEG;
    rgb->color_primaries = yuv->color_primaries;
    rgb->color_trc = yuv->color_trc;
    rgb->colorspace = AVCOL_SPC_RGB;
    rgb->color_range = AVCOL_RANGE_JPEG;
}

/* The value white of pixel format `fmt` comes out with at 16 bits: 65535,
 * or a little less where swscale's gain is 255/256 (FFmpeg 9). Measured
 * with a white 8-bit picture sent through `fmt`; 65535 if it cannot be. */
static int measure_white(enum AVPixelFormat fmt) {
    int white = 65535;
    const AVPixFmtDescriptor *d = av_pix_fmt_desc_get(fmt);
    if (!d || (d->flags & AV_PIX_FMT_FLAG_RGB) || !sws_isSupportedOutput(fmt)) return white;
    struct SwsContext *in = NULL, *out = NULL;
    AVFrame *f[3] = {av_frame_alloc(), av_frame_alloc(), av_frame_alloc()};
    if (!f[0] || !f[1] || !f[2]) goto done;
    const enum AVPixelFormat fmts[3] = {AV_PIX_FMT_RGBA, fmt, AV_PIX_FMT_RGBA64LE};
    for (int i = 0; i < 3; i++) {
        f[i]->format = fmts[i];
        f[i]->width = f[i]->height = 16;
        if (av_frame_get_buffer(f[i], 0) < 0) goto done;
    }
    for (int y = 0; y < 16; y++) memset(f[0]->data[0] + y * f[0]->linesize[0], 255, 16 * 4);
    describe(f[1], SWS_CS_ITU709, 0, f[0]);
    describe(f[1], SWS_CS_ITU709, 0, f[2]);
    in = sws_alloc_context();
    if (!in) goto done;
    av_opt_set_int(in, "srcw", 16, 0);
    av_opt_set_int(in, "srch", 16, 0);
    av_opt_set_int(in, "src_format", AV_PIX_FMT_RGBA, 0);
    av_opt_set_int(in, "dstw", 16, 0);
    av_opt_set_int(in, "dsth", 16, 0);
    av_opt_set_int(in, "dst_format", fmt, 0);
    av_opt_set_int(in, "sws_flags", SWS_BICUBIC, 0);
    const int *cs = sws_getCoefficients(SWS_CS_ITU709);
    sws_setColorspaceDetails(in, cs, 1, cs, 0, 0, 1 << 16, 1 << 16);
    out = make_sws(16, 16, fmt, SWS_CS_ITU709, 0, 16, 16, AV_PIX_FMT_RGBA64LE);
    if (sws_init_context(in, NULL, NULL) < 0 || !out) goto done;
    if (sws_scale_frame(in, f[1], f[0]) < 0 || sws_scale_frame(out, f[2], f[1]) < 0) goto done;
    const uint8_t *p = f[2]->data[0] + 8 * f[2]->linesize[0] + 8 * 8;
    int got = p[2] | p[3] << 8; /* green */
    /* Anything else than a small offset is not this. */
    if (got > 64000) white = got;
done:
    sws_freeContext(in);
    sws_freeContext(out);
    for (int i = 0; i < 3; i++) av_frame_free(&f[i]);
    return white;
}

static int convert(lsr_video *v, AVFrame *f, uint8_t *rgba, char *err, int errlen) {
    int w = v->width, h = v->height;
    const enum AVPixelFormat fmt = (enum AVPixelFormat)f->format;
    const enum AVPixelFormat out = v->deep ? AV_PIX_FMT_RGBA64LE : AV_PIX_FMT_RGBA;
    /* The stream's own matrix, else by its height. */
    int cs = f->colorspace == AVCOL_SPC_UNSPECIFIED
                 ? (h >= 720 ? SWS_CS_ITU709 : SWS_CS_ITU601)
                 : (int)f->colorspace;
    int full = f->color_range == AVCOL_RANGE_JPEG;
    if (!v->sws || v->sws_w != f->width || v->sws_h != f->height || v->sws_fmt != fmt ||
        v->sws_cs != cs || v->sws_full != full) {
        sws_freeContext(v->sws);
        v->sws = make_sws(f->width, f->height, fmt, cs, full, w, h, out);
        if (!v->sws) {
            set_err(err, errlen, "no conversion from this pixel format", 0);
            return -1;
        }
        if (v->deep && v->sws_fmt != fmt) v->white = measure_white(fmt);
        v->sws_w = f->width;
        v->sws_h = f->height;
        v->sws_fmt = fmt;
        v->sws_cs = cs;
        v->sws_full = full;
    }
    AVFrame *o = v->out;
    o->format = out;
    o->width = w;
    o->height = h;
    describe(f, cs, full, o);
    /* The caller's memory; swscale writes to a frame that has a buffer. */
    int texel = v->deep ? 8 : 4;
    o->buf[0] = av_buffer_create(rgba, (size_t)w * (size_t)h * (size_t)texel, keep, NULL, 0);
    if (!o->buf[0]) {
        set_err(err, errlen, "out of memory", 0);
        return -1;
    }
    o->data[0] = rgba;
    o->linesize[0] = w * texel;
    int r = sws_scale_frame(v->sws, o, f);
    av_frame_unref(o);
    if (r < 0) {
        set_err(err, errlen, "converting the frame", r);
        return -1;
    }
    return 0;
}

/* Decodes frames until the one with index >= `index` (or the end). Returns
 * 1 when it was converted into `rgba`, 0 at the end, -1 on error. */
static int decode_to(lsr_video *v, int64_t index, uint8_t *rgba, char *err, int errlen) {
    for (;;) {
        int r = avcodec_receive_frame(v->dec, v->frame);
        if (r == 0) {
            int64_t t = v->frame->best_effort_timestamp;
            if (t == AV_NOPTS_VALUE) t = v->frame->pts;
            int64_t got = t == AV_NOPTS_VALUE ? (v->next < 0 ? 0 : v->next) : index_of(v, t);
            v->next = got + 1;
            if (got < index) {
                av_frame_unref(v->frame);
                continue;
            }
            AVFrame *f = v->frame;
            if (v->hw_device && f->format == v->hw_format) {
                r = av_hwframe_transfer_data(v->sw_frame, f, 0);
                if (r < 0) {
                    av_frame_unref(v->frame);
                    set_err(err, errlen, "copying the frame from the GPU", r);
                    return -1;
                }
                v->sw_frame->colorspace = f->colorspace;
                v->sw_frame->color_range = f->color_range;
                v->sw_frame->color_primaries = f->color_primaries;
                v->sw_frame->color_trc = f->color_trc;
                f = v->sw_frame;
            }
            r = convert(v, f, rgba, err, errlen);
            av_frame_unref(v->sw_frame);
            av_frame_unref(v->frame);
            return r < 0 ? -1 : 1;
        }
        if (r == AVERROR_EOF) return 0;
        if (r != AVERROR(EAGAIN)) {
            set_err(err, errlen, "decoding", r);
            return -1;
        }
        if (v->eof) return 0;
        /* The decoder wants input. */
        for (;;) {
            r = av_read_frame(v->fmt, v->pkt);
            if (r == AVERROR_EOF) {
                v->eof = 1;
                avcodec_send_packet(v->dec, NULL);
                break;
            }
            if (r < 0) {
                set_err(err, errlen, "reading", r);
                return -1;
            }
            if (v->pkt->stream_index != v->stream) {
                av_packet_unref(v->pkt);
                continue;
            }
            r = avcodec_send_packet(v->dec, v->pkt);
            av_packet_unref(v->pkt);
            if (r < 0 && r != AVERROR(EAGAIN) && r != AVERROR_INVALIDDATA) {
                set_err(err, errlen, "decoding", r);
                return -1;
            }
            break;
        }
    }
}

/* Decodes frame `index` (0-based, display order) into `rgba` (width x height
 * x 4 bytes, or x 8 for a deep stream). Returns 0 on success, -1 with a message in `err`. */
int lsr_video_frame(lsr_video *v, int64_t index, uint8_t *rgba, char *err, int errlen) {
    if (index < 0 || index >= v->count) {
        set_err(err, errlen, "frame out of range", 0);
        return -1;
    }
    /* Decoding forward is cheaper than seeking for a short way. */
    int forward = v->next >= 0 && index >= v->next && index - v->next < 48 && !v->eof;
    if (!forward) {
        int64_t k = index;
        while (k > 0 && !v->key[k]) k--;
        int r = av_seek_frame(v->fmt, v->stream, v->pts[k], AVSEEK_FLAG_BACKWARD);
        if (r < 0) {
            set_err(err, errlen, "seeking", r);
            return -1;
        }
        avcodec_flush_buffers(v->dec);
        v->eof = 0;
        v->next = -1;
    }
    int r = decode_to(v, index, rgba, err, errlen);
    if (r == 0) {
        set_err(err, errlen, "the video ended before this frame", 0);
        return -1;
    }
    return r < 0 ? -1 : 0;
}

/* The value white comes out with in a deep frame (65535, or a little less):
 * known once a frame was decoded. */
int lsr_video_white(const lsr_video *v) { return v->white; }

/* libavcodec's version, as AV_VERSION_INT. */
unsigned lsr_video_avcodec_version(void) { return avcodec_version(); }
