/*
 * A small, stable C interface over FFmpeg for Lasair's video output
 * (FR-S10, PRD A51): RGBA frames in (8 bits a channel, or 16-bit floats for
 * a 16-bit project, PRD A112), one video stream in a .mov or .mp4 out.
 *
 * Like the decoding shim (ffmpeg_shim.c) it is compiled against the
 * installed FFmpeg headers and linked to FFmpeg's shared libraries, so the
 * libraries stay replaceable (LGPL). The encoder is chosen by name by the
 * caller, which only ever names LGPL encoders: prores_ks, and the
 * platform's hardware H.264/H.265 encoders (VideoToolbox, NVENC, Media
 * Foundation). GPL encoders (libx264, libx265) are never requested, so an
 * LGPL FFmpeg build is enough.
 *
 * Frames are converted from full-range RGBA to the encoder's YUV format
 * with the BT.709 matrix at limited range, and the stream is tagged
 * BT.709 so decoders convert back with the same matrix. An HDR stream
 * (`hdr`) is 10-bit, and its frames hold PQ values with BT.2020 primaries
 * already: only the matrix and the tags differ here.
 *
 * Not thread-safe: one thread per handle.
 */

#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/imgutils.h>
#include <libavutil/opt.h>
#include <libavutil/pixdesc.h>
#include <libswscale/swscale.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct lsr_encoder {
    AVFormatContext *fmt;
    AVCodecContext *enc;
    AVStream *st;
    AVFrame *frame;
    /* Describes the caller's RGBA buffer (no data of its own). */
    AVFrame *rgba;
    AVPacket *pkt;
    struct SwsContext *sws;
    int64_t next_pts;
    /* Packet streams: the frames' time base (one frame a tick). */
    AVRational time_base;
    int width, height;
    /* Bytes a pixel of the caller's frames: 4 (RGBA8) or 8 (RGBA halves). */
    int texel;
    int header_written;
} lsr_encoder;

/* The pixel format of the caller's frames: RGBA8, or with `half` RGBA
 * 16-bit floats (little-endian), which swscale reads since FFmpeg 6.0. */
static enum AVPixelFormat input_format(int half) {
    if (!half) return AV_PIX_FMT_RGBA;
#if LIBSWSCALE_VERSION_INT >= AV_VERSION_INT(7, 1, 100)
    return AV_PIX_FMT_RGBAF16LE;
#else
    return AV_PIX_FMT_NONE;
#endif
}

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

/* 1 when the linked FFmpeg has an encoder of this name. */
int lsr_encoder_available(const char *name) {
    return avcodec_find_encoder_by_name(name) != NULL;
}

/* The software pixel formats the encoder accepts, terminated by NONE. */
static const enum AVPixelFormat *pixel_formats(const AVCodec *codec, AVCodecContext *ctx) {
#if LIBAVCODEC_VERSION_INT >= AV_VERSION_INT(61, 13, 100)
    const void *list = NULL;
    int n = 0;
    if (avcodec_get_supported_config(ctx, codec, AV_CODEC_CONFIG_PIX_FORMAT, 0, &list, &n) < 0)
        return NULL;
    return (const enum AVPixelFormat *)list;
#else
    (void)ctx;
    return codec->pix_fmts;
#endif
}

static enum AVPixelFormat choose_format(const AVCodec *codec, AVCodecContext *ctx, int alpha,
                                        int hdr) {
    if (!strcmp(codec->name, "prores_ks"))
        return alpha ? AV_PIX_FMT_YUVA444P10LE : AV_PIX_FMT_YUV422P10LE;
    const enum AVPixelFormat *fmts = pixel_formats(codec, ctx);
    if (!fmts) return hdr ? AV_PIX_FMT_NONE : AV_PIX_FMT_YUV420P;
    if (hdr) {
        /* 10 bits or nothing: PQ in 8 shows steps everywhere. */
        for (const enum AVPixelFormat *p = fmts; *p != AV_PIX_FMT_NONE; p++) {
            if (*p == AV_PIX_FMT_P010LE) return *p;
        }
        return AV_PIX_FMT_NONE;
    }
    const enum AVPixelFormat preferred[] = {AV_PIX_FMT_NV12, AV_PIX_FMT_YUV420P};
    for (size_t i = 0; i < sizeof preferred / sizeof preferred[0]; i++) {
        for (const enum AVPixelFormat *p = fmts; *p != AV_PIX_FMT_NONE; p++) {
            if (*p == preferred[i]) return *p;
        }
    }
    for (const enum AVPixelFormat *p = fmts; *p != AV_PIX_FMT_NONE; p++) {
        const AVPixFmtDescriptor *d = av_pix_fmt_desc_get(*p);
        if (d && !(d->flags & AV_PIX_FMT_FLAG_HWACCEL)) return *p;
    }
    return AV_PIX_FMT_NONE;
}

/* The colour description of the caller's RGB frames: full range, sRGB (or
 * PQ with BT.2020 primaries). */
static void describe_rgb(AVFrame *f, int hdr) {
    f->color_primaries = hdr ? AVCOL_PRI_BT2020 : AVCOL_PRI_BT709;
    f->color_trc = hdr ? AVCOL_TRC_SMPTE2084 : AVCOL_TRC_IEC61966_2_1;
    f->colorspace = AVCOL_SPC_RGB;
    f->color_range = AVCOL_RANGE_JPEG;
}

/* The colour description of the encoder's YUV frames: BT.709 (or BT.2020
 * and PQ), limited. */
static void describe_yuv(AVFrame *f, int hdr) {
    f->color_primaries = hdr ? AVCOL_PRI_BT2020 : AVCOL_PRI_BT709;
    f->color_trc = hdr ? AVCOL_TRC_SMPTE2084 : AVCOL_TRC_BT709;
    f->colorspace = hdr ? AVCOL_SPC_BT2020_NCL : AVCOL_SPC_BT709;
    f->color_range = AVCOL_RANGE_MPEG;
}

/* RGB `in_fmt` to YUV `out_fmt`: full-range RGB in, BT.709 at limited
 * range out. FFmpeg 8 reads this from the frames' colour fields in
 * sws_scale_frame (without them it converted RGBA to 10-bit 4:2:2 with
 * the wrong matrix); older versions use the details set here. */
static struct SwsContext *make_sws(int width, int height, enum AVPixelFormat in_fmt,
                                   enum AVPixelFormat out_fmt, int hdr) {
    struct SwsContext *sws = sws_alloc_context();
    if (!sws) return NULL;
    av_opt_set_int(sws, "srcw", width, 0);
    av_opt_set_int(sws, "srch", height, 0);
    av_opt_set_int(sws, "src_format", in_fmt, 0);
    av_opt_set_int(sws, "dstw", width, 0);
    av_opt_set_int(sws, "dsth", height, 0);
    av_opt_set_int(sws, "dst_format", out_fmt, 0);
    av_opt_set_int(sws, "sws_flags", SWS_BICUBIC | SWS_ACCURATE_RND | SWS_FULL_CHR_H_INT, 0);
    const int *matrix = sws_getCoefficients(hdr ? SWS_CS_BT2020 : SWS_CS_ITU709);
    sws_setColorspaceDetails(sws, matrix, 1, matrix, 0, 0, 1 << 16, 1 << 16);
    if (sws_init_context(sws, NULL, NULL) < 0) {
        sws_freeContext(sws);
        return NULL;
    }
    return sws;
}

/* The luma of the first pixel of a 2x2 frame of `in_fmt`, all of whose
 * channels are `level` (0 or 1), converted to `out_fmt`; -1 on failure. */
static int luma_of(enum AVPixelFormat in_fmt, enum AVPixelFormat out_fmt, int level, int hdr) {
    int y = -1;
    struct SwsContext *sws = make_sws(2, 2, in_fmt, out_fmt, hdr);
    AVFrame *src = av_frame_alloc(), *dst = av_frame_alloc();
    if (!sws || !src || !dst) goto done;
    src->format = in_fmt;
    src->width = src->height = 2;
    describe_rgb(src, hdr);
    dst->format = out_fmt;
    dst->width = dst->height = 2;
    describe_yuv(dst, hdr);
    if (av_frame_get_buffer(src, 0) < 0 || av_frame_get_buffer(dst, 0) < 0) goto done;
    for (int row = 0; row < 2; row++) {
        uint8_t *p = src->data[0] + row * src->linesize[0];
        if (in_fmt == AV_PIX_FMT_RGBA) {
            memset(p, level ? 255 : 0, 8);
        } else {
            /* Half floats: 1.0 is 0x3c00, 0.0 is 0. */
            for (int i = 0; i < 8; i++) {
                p[2 * i] = 0;
                p[2 * i + 1] = level ? 0x3c : 0;
            }
        }
    }
    if (sws_scale_frame(sws, dst, src) < 0) goto done;
    const AVPixFmtDescriptor *d = av_pix_fmt_desc_get(out_fmt);
    if (!d) goto done;
    y = d->comp[0].depth > 8 ? (dst->data[0][0] | dst->data[0][1] << 8) : dst->data[0][0];
done:
    sws_freeContext(sws);
    av_frame_free(&src);
    av_frame_free(&dst);
    return y;
}

/* What a 16-bit float frame must be multiplied by (RGB only) to come out
 * of swscale at the levels an 8-bit one does for the encoder `name` with
 * `profile`: FFmpeg 9 converts 16-bit RGB with a gain of 256/255, so
 * white lands 3 codes above legal white in 10 bits. Measured here rather
 * than assumed, so a version without the offset gets 1. 1 also when it
 * cannot be measured. */
double lsr_encoder_half_gain(const char *name, int profile, int hdr) {
    enum AVPixelFormat half = input_format(1);
    const AVCodec *codec = avcodec_find_encoder_by_name(name);
    if (!codec || half == AV_PIX_FMT_NONE) return 1.0;
    AVCodecContext *ctx = avcodec_alloc_context3(codec);
    if (!ctx) return 1.0;
    enum AVPixelFormat out = choose_format(codec, ctx, profile >= 4, hdr);
    avcodec_free_context(&ctx);
    if (out == AV_PIX_FMT_NONE) return 1.0;
    int w8 = luma_of(AV_PIX_FMT_RGBA, out, 1, hdr), b8 = luma_of(AV_PIX_FMT_RGBA, out, 0, hdr);
    int wh = luma_of(half, out, 1, hdr), bh = luma_of(half, out, 0, hdr);
    if (w8 < 0 || b8 < 0 || wh < 0 || bh < 0 || wh <= bh || w8 <= b8) return 1.0;
    return (double)(w8 - b8) / (double)(wh - bh);
}

void lsr_encoder_free(lsr_encoder *e) {
    if (!e) return;
    sws_freeContext(e->sws);
    av_frame_free(&e->frame);
    av_frame_free(&e->rgba);
    av_packet_free(&e->pkt);
    avcodec_free_context(&e->enc);
    if (e->fmt) {
        if (e->fmt->pb && !(e->fmt->oformat->flags & AVFMT_NOFILE)) avio_closep(&e->fmt->pb);
        avformat_free_context(e->fmt);
    }
    free(e);
}

/* A MOV or MP4 file has its index (the moov atom) at the end, so one cut
 * short by a crash or a power cut cannot be played at all. Written in
 * fragments it can be, up to its last whole fragment: one starts at a
 * keyframe, at most once a second. With `hybrid_fragmented` the muxer
 * turns the file into an ordinary one when it is finished, so a recording
 * that ends well opens in every player and editor as before.
 *
 * A muxer without the option (another container, an older FFmpeg) writes
 * as it always did. */
static void make_recoverable(AVFormatContext *fmt) {
    if (!fmt->priv_data || !fmt->oformat->priv_class) return;
    if (av_opt_set(fmt->priv_data, "movflags", "+hybrid_fragmented+frag_keyframe", 0) < 0) return;
    av_opt_set_int(fmt->priv_data, "min_frag_duration", 1000000, 0);
}

/* Opens `path` (container from the extension) for `width` x `height`
 * frames at fps_num/fps_den with the encoder `name`. `profile` is the
 * ProRes profile for prores_ks (2 standard, 3 HQ, 4 4444 with alpha) and
 * ignored otherwise; `bitrate` (bits per second) applies to the H.264 and
 * H.265 encoders. NULL with a message in `err` on failure. */
lsr_encoder *lsr_encoder_open(const char *path, const char *name, int width, int height,
                              int fps_num, int fps_den, int profile, int64_t bitrate, int half,
                              int hdr, char *err, int errlen) {
    av_log_set_level(AV_LOG_FATAL);
    const enum AVPixelFormat in_fmt = input_format(half);
    if (in_fmt == AV_PIX_FMT_NONE || !sws_isSupportedInput(in_fmt)) {
        set_err(err, errlen, "this FFmpeg cannot read 16-bit float frames (FFmpeg 6.0 or later is needed)", 0);
        return NULL;
    }
    if (width <= 0 || height <= 0 || width % 2 || height % 2) {
        set_err(err, errlen, "frame width and height must be even and positive", 0);
        return NULL;
    }
    const AVCodec *codec = avcodec_find_encoder_by_name(name);
    if (!codec) {
        set_err(err, errlen, "this FFmpeg build has no such encoder", 0);
        return NULL;
    }
    lsr_encoder *e = calloc(1, sizeof *e);
    if (!e) {
        set_err(err, errlen, "out of memory", 0);
        return NULL;
    }
    e->width = width;
    e->height = height;
    e->texel = half ? 8 : 4;
    int r = avformat_alloc_output_context2(&e->fmt, NULL, NULL, path);
    if (r < 0 || !e->fmt) {
        set_err(err, errlen, "no container format for this file extension", r);
        goto fail;
    }
    if (avformat_query_codec(e->fmt->oformat, codec->id, FF_COMPLIANCE_NORMAL) != 1) {
        set_err(err, errlen, "this container cannot hold this codec (use .mov)", 0);
        goto fail;
    }
    e->st = avformat_new_stream(e->fmt, NULL);
    e->enc = avcodec_alloc_context3(codec);
    e->frame = av_frame_alloc();
    e->rgba = av_frame_alloc();
    e->pkt = av_packet_alloc();
    if (!e->st || !e->enc || !e->frame || !e->rgba || !e->pkt) {
        set_err(err, errlen, "out of memory", 0);
        goto fail;
    }
    AVCodecContext *c = e->enc;
    c->width = width;
    c->height = height;
    c->time_base = (AVRational){fps_den, fps_num};
    c->framerate = (AVRational){fps_num, fps_den};
    c->sample_aspect_ratio = (AVRational){1, 1};
    c->pix_fmt = choose_format(codec, c, profile >= 4, hdr);
    if (c->pix_fmt == AV_PIX_FMT_NONE) {
        set_err(err, errlen,
                hdr ? "the encoder takes no 10-bit frames"
                    : "the encoder takes no software pixel format",
                0);
        goto fail;
    }
    c->color_primaries = hdr ? AVCOL_PRI_BT2020 : AVCOL_PRI_BT709;
    c->color_trc = hdr ? AVCOL_TRC_SMPTE2084 : AVCOL_TRC_BT709;
    c->colorspace = hdr ? AVCOL_SPC_BT2020_NCL : AVCOL_SPC_BT709;
    c->color_range = AVCOL_RANGE_MPEG;
    c->thread_count = 0;
    AVDictionary *opts = NULL;
    if (!strcmp(codec->name, "prores_ks")) {
        char p[8];
        snprintf(p, sizeof p, "%d", profile);
        av_dict_set(&opts, "profile", p, 0);
        if (profile >= 4) av_dict_set(&opts, "alpha_bits", "16", 0);
    } else {
        /* One keyframe a second, no B-frames: quick to seek and to decode. */
        c->gop_size = fps_den > 0 ? (fps_num + fps_den - 1) / fps_den : 30;
        c->max_b_frames = 0;
        if (bitrate > 0) c->bit_rate = bitrate;
    }
    if (e->fmt->oformat->flags & AVFMT_GLOBALHEADER) c->flags |= AV_CODEC_FLAG_GLOBAL_HEADER;
    r = avcodec_open2(c, codec, &opts);
    av_dict_free(&opts);
    if (r < 0) {
        set_err(err, errlen, "opening the encoder (is the hardware encoder present?)", r);
        goto fail;
    }
    r = avcodec_parameters_from_context(e->st->codecpar, c);
    if (r < 0) {
        set_err(err, errlen, "stream parameters", r);
        goto fail;
    }
    e->st->time_base = c->time_base;
    e->st->avg_frame_rate = c->framerate;
    /* Apple players want HEVC tagged hvc1. */
    if (codec->id == AV_CODEC_ID_HEVC) e->st->codecpar->codec_tag = MKTAG('h', 'v', 'c', '1');

    e->frame->format = c->pix_fmt;
    describe_yuv(e->frame, hdr);
    e->rgba->format = in_fmt;
    e->rgba->width = width;
    e->rgba->height = height;
    e->rgba->linesize[0] = width * e->texel;
    describe_rgb(e->rgba, hdr);
    e->frame->width = width;
    e->frame->height = height;
    r = av_frame_get_buffer(e->frame, 0);
    if (r < 0) {
        set_err(err, errlen, "frame buffer", r);
        goto fail;
    }
    e->sws = make_sws(width, height, in_fmt, c->pix_fmt, hdr);
    if (!e->sws) {
        set_err(err, errlen, "no conversion to the encoder's pixel format", 0);
        goto fail;
    }

    if (!(e->fmt->oformat->flags & AVFMT_NOFILE)) {
        /* Local files only: an output path such as `http://...` or
         * `tcp://...` must not make FFmpeg send the recording anywhere. */
        AVDictionary *io_opts = NULL;
        r = av_dict_set(&io_opts, "protocol_whitelist", "file", 0);
        if (r >= 0) {
            r = avio_open2(&e->fmt->pb, path, AVIO_FLAG_WRITE, NULL, &io_opts);
        }
        av_dict_free(&io_opts);
        if (r < 0) {
            set_err(err, errlen, "creating the file", r);
            goto fail;
        }
    }
    make_recoverable(e->fmt);
    r = avformat_write_header(e->fmt, NULL);
    if (r < 0) {
        set_err(err, errlen, "writing the file header", r);
        goto fail;
    }
    e->header_written = 1;
    return e;
fail:
    lsr_encoder_free(e);
    return NULL;
}

/* Sends `frame` (NULL: flush) and writes every packet that comes out. */
static int drain(lsr_encoder *e, AVFrame *frame, char *err, int errlen) {
    int r = avcodec_send_frame(e->enc, frame);
    if (r < 0) {
        set_err(err, errlen, "encoding", r);
        return -1;
    }
    for (;;) {
        r = avcodec_receive_packet(e->enc, e->pkt);
        if (r == AVERROR(EAGAIN) || r == AVERROR_EOF) return 0;
        if (r < 0) {
            set_err(err, errlen, "encoding", r);
            return -1;
        }
        av_packet_rescale_ts(e->pkt, e->enc->time_base, e->st->time_base);
        e->pkt->stream_index = e->st->index;
        int key = e->pkt->flags & AV_PKT_FLAG_KEY;
        r = av_interleaved_write_frame(e->fmt, e->pkt);
        if (r < 0) {
            set_err(err, errlen, "writing", r);
            return -1;
        }
        /* A keyframe closes the fragment before it (`make_recoverable`).
         * FFmpeg keeps up to 256 KiB of a file in memory; a fragment that
         * a crash would take with it there recovers nothing. */
        if (key && e->fmt->pb) avio_flush(e->fmt->pb);
    }
}

/* Encodes one frame of the opened input format (width x height pixels of
 * 4 or 8 bytes, tightly packed). */
int lsr_encoder_push(lsr_encoder *e, const uint8_t *rgba, char *err, int errlen) {
    int r = av_frame_make_writable(e->frame);
    if (r < 0) {
        set_err(err, errlen, "frame buffer", r);
        return -1;
    }
    /* The frames carry their colour description, so swscale converts
     * full-range RGB to BT.709 limited-range YUV whichever path it takes. */
    e->rgba->data[0] = (uint8_t *)rgba;
    r = sws_scale_frame(e->sws, e->frame, e->rgba);
    e->rgba->data[0] = NULL;
    if (r < 0) {
        set_err(err, errlen, "converting the frame", r);
        return -1;
    }
    e->frame->pts = e->next_pts++;
    return drain(e, e->frame, err, errlen);
}

/* Opens `path` (.mov) for a stream of frames encoded by the caller: HAP,
 * whose frames Lasair makes itself (`hap.rs`, from blocks compressed on
 * the GPU), with the sample description `tag` (Hap1, Hap5, HapY). Every
 * frame is a keyframe. The file is written in fragments like the others
 * (`make_recoverable`). NULL with a message in `err` on failure. */
lsr_encoder *lsr_packets_open(const char *path, uint32_t tag, int width, int height, int fps_num,
                              int fps_den, char *err, int errlen) {
    av_log_set_level(AV_LOG_FATAL);
    if (width <= 0 || height <= 0 || fps_num <= 0 || fps_den <= 0) {
        set_err(err, errlen, "a size and a frame rate are needed", 0);
        return NULL;
    }
    lsr_encoder *e = calloc(1, sizeof *e);
    if (!e) {
        set_err(err, errlen, "out of memory", 0);
        return NULL;
    }
    e->width = width;
    e->height = height;
    int r = avformat_alloc_output_context2(&e->fmt, NULL, NULL, path);
    if (r < 0 || !e->fmt) {
        set_err(err, errlen, "no container format for this file extension", r);
        goto fail;
    }
    if (avformat_query_codec(e->fmt->oformat, AV_CODEC_ID_HAP, FF_COMPLIANCE_NORMAL) != 1) {
        set_err(err, errlen, "this container cannot hold HAP (use .mov)", 0);
        goto fail;
    }
    e->st = avformat_new_stream(e->fmt, NULL);
    e->pkt = av_packet_alloc();
    if (!e->st || !e->pkt) {
        set_err(err, errlen, "out of memory", 0);
        goto fail;
    }
    AVCodecParameters *par = e->st->codecpar;
    par->codec_type = AVMEDIA_TYPE_VIDEO;
    par->codec_id = AV_CODEC_ID_HAP;
    par->codec_tag = tag;
    par->width = width;
    par->height = height;
    par->sample_aspect_ratio = (AVRational){1, 1};
    e->time_base = (AVRational){fps_den, fps_num};
    e->st->time_base = e->time_base;
    e->st->avg_frame_rate = (AVRational){fps_num, fps_den};
    if (!(e->fmt->oformat->flags & AVFMT_NOFILE)) {
        AVDictionary *io_opts = NULL;
        r = av_dict_set(&io_opts, "protocol_whitelist", "file", 0);
        if (r >= 0) r = avio_open2(&e->fmt->pb, path, AVIO_FLAG_WRITE, NULL, &io_opts);
        av_dict_free(&io_opts);
        if (r < 0) {
            set_err(err, errlen, "creating the file", r);
            goto fail;
        }
    }
    make_recoverable(e->fmt);
    r = avformat_write_header(e->fmt, NULL);
    if (r < 0) {
        set_err(err, errlen, "writing the file header", r);
        goto fail;
    }
    e->header_written = 1;
    return e;
fail:
    lsr_encoder_free(e);
    return NULL;
}

/* Writes one frame of `len` bytes, made by the caller, as a keyframe. */
int lsr_packets_write(lsr_encoder *e, const uint8_t *data, int len, char *err, int errlen) {
    if (len <= 0) {
        set_err(err, errlen, "an empty frame", 0);
        return -1;
    }
    av_packet_unref(e->pkt);
    int r = av_new_packet(e->pkt, len);
    if (r < 0) {
        set_err(err, errlen, "out of memory", r);
        return -1;
    }
    memcpy(e->pkt->data, data, (size_t)len);
    e->pkt->pts = e->pkt->dts = e->next_pts++;
    e->pkt->duration = 1;
    e->pkt->flags |= AV_PKT_FLAG_KEY;
    e->pkt->stream_index = e->st->index;
    av_packet_rescale_ts(e->pkt, e->time_base, e->st->time_base);
    r = av_interleaved_write_frame(e->fmt, e->pkt);
    if (r < 0) {
        set_err(err, errlen, "writing", r);
        return -1;
    }
    /* Each fragment closes at a keyframe (every frame here) at most once
     * a second; flush so a crash keeps what was written. */
    if (e->fmt->pb) avio_flush(e->fmt->pb);
    return 0;
}

/* Flushes the encoder, writes the file trailer and frees the handle. */
int lsr_encoder_finish(lsr_encoder *e, char *err, int errlen) {
    /* A packet stream (lsr_packets_open) has no encoder to drain. */
    int r = e->enc ? drain(e, NULL, err, errlen) : 0;
    if (r == 0) {
        int t = av_write_trailer(e->fmt);
        if (t < 0) {
            set_err(err, errlen, "finishing the file", t);
            r = -1;
        }
    }
    lsr_encoder_free(e);
    return r;
}
