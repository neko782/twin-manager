#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext.h>
#include <libavutil/imgutils.h>
#include <libswscale/swscale.h>
#include <string.h>

typedef struct {
    AVCodecContext *ctx;
    AVBufferRef *device;
    enum AVPixelFormat hw_format;
    AVFrame *frame, *plain;
    AVPacket *packet;
    struct SwsContext *scale;
} Decoder;

void tm_close(Decoder *d) {
    if (!d) return;
    avcodec_free_context(&d->ctx);
    av_buffer_unref(&d->device);
    av_frame_free(&d->frame);
    av_frame_free(&d->plain);
    av_packet_free(&d->packet);
    sws_freeContext(d->scale);
    av_free(d);
}

/* Refuses instead of quietly falling back to the processor. */
static enum AVPixelFormat pick(AVCodecContext *c, const enum AVPixelFormat *f) {
    Decoder *d = c->opaque;
    for (; *f != AV_PIX_FMT_NONE; f++)
        if (*f == d->hw_format) return *f;
    return AV_PIX_FMT_NONE;
}

static Decoder *open_with(const AVCodec *codec, enum AVHWDeviceType type) {
    Decoder *d = av_mallocz(sizeof *d);
    if (!d) return NULL;
    d->hw_format = AV_PIX_FMT_NONE;
    d->ctx = avcodec_alloc_context3(codec);
    d->frame = av_frame_alloc();
    d->plain = av_frame_alloc();
    d->packet = av_packet_alloc();
    if (!d->ctx || !d->frame || !d->plain || !d->packet) goto fail;
    d->ctx->opaque = d;
    d->ctx->flags |= AV_CODEC_FLAG_LOW_DELAY;
    d->ctx->thread_count = 1;
    if (type != AV_HWDEVICE_TYPE_NONE) {
        const AVCodecHWConfig *h;
        for (int i = 0; (h = avcodec_get_hw_config(codec, i)); i++)
            if (h->device_type == type && (h->methods & AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX)) break;
        if (!h || av_hwdevice_ctx_create(&d->device, type, NULL, NULL, 0) < 0) goto fail;
        d->hw_format = h->pix_fmt;
        d->ctx->hw_device_ctx = av_buffer_ref(d->device);
        d->ctx->get_format = pick;
    } else {
        /* Slices only: frame threads would add a frame of delay each. */
        d->ctx->thread_count = 4;
        d->ctx->thread_type = FF_THREAD_SLICE;
    }
    if (avcodec_open2(d->ctx, codec, NULL) < 0) goto fail;
    return d;
fail:
    tm_close(d);
    return NULL;
}

/* attempt: 0.. are hardware interfaces, -1 is software. NULL if unavailable. */
Decoder *tm_open(int codec, int attempt) {
    static const enum AVHWDeviceType types[] = { AV_HWDEVICE_TYPE_CUDA, AV_HWDEVICE_TYPE_VAAPI, AV_HWDEVICE_TYPE_VULKAN };
    static const char *names[] = { "h264", "hevc", "av1" };
    av_log_set_level(AV_LOG_QUIET);
    if (codec < 0 || codec > 2 || attempt > 2) return NULL;
    const AVCodec *c;
    if (attempt < 0) c = codec == 2 ? avcodec_find_decoder(AV_CODEC_ID_AV1) : avcodec_find_decoder_by_name(names[codec]);
    else c = avcodec_find_decoder_by_name(names[codec]);
    return c ? open_with(c, attempt < 0 ? AV_HWDEVICE_TYPE_NONE : types[attempt]) : NULL;
}

/* 1: a picture is ready, 0: none yet, negative: error. */
int tm_decode(Decoder *d, const uint8_t *data, int len, int *w, int *h) {
    int r = av_new_packet(d->packet, len), got = 0;
    if (r < 0) return r;
    memcpy(d->packet->data, data, len);
    r = avcodec_send_packet(d->ctx, d->packet);
    av_packet_unref(d->packet);
    if (r < 0) return r;
    /* Only the newest one matters. */
    while ((r = avcodec_receive_frame(d->ctx, d->frame)) >= 0) {
        got = 1;
        av_frame_unref(d->plain);
        if (d->frame->format == d->hw_format) {
            if ((r = av_hwframe_transfer_data(d->plain, d->frame, 0)) < 0) return r;
            av_frame_copy_props(d->plain, d->frame);
            d->plain->width = d->frame->width;
            d->plain->height = d->frame->height;
        } else av_frame_move_ref(d->plain, d->frame);
        av_frame_unref(d->frame);
    }
    if (r != AVERROR(EAGAIN)) return r;
    *w = d->plain->width;
    *h = d->plain->height;
    return got;
}

int tm_rgba(Decoder *d, uint8_t *out) {
    AVFrame *f = d->plain;
    d->scale = sws_getCachedContext(d->scale, f->width, f->height, f->format, f->width, f->height, AV_PIX_FMT_RGBA, SWS_BILINEAR, NULL, NULL, NULL);
    if (!d->scale) return -1;
    int space = f->colorspace == AVCOL_SPC_BT709 ? SWS_CS_ITU709 : SWS_CS_ITU601;
    sws_setColorspaceDetails(d->scale, sws_getCoefficients(space), f->color_range == AVCOL_RANGE_JPEG, sws_getCoefficients(SWS_CS_DEFAULT), 1, 0, 1 << 16, 1 << 16);
    uint8_t *planes[4] = { out };
    int strides[4] = { f->width * 4 };
    return sws_scale(d->scale, (const uint8_t *const *)f->data, f->linesize, 0, f->height, planes, strides);
}
