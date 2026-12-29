// FFmpeg owns all codec/device structures and the downloaded picture. Rust owns
// the packet source, the color conversion and the lifetime of this decoder.
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include <dlfcn.h>
#include <errno.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <libavcodec/avcodec.h>
#include <libavutil/error.h>
#include <libavutil/hwcontext.h>
#include <libavutil/pixdesc.h>

typedef struct {
    AVCodecContext *codec;
    AVPacket *packet;
    AVFrame *incoming;
    AVFrame *latest;
    AVFrame *host;
    AVBufferRef *host_pool;
    enum AVPixelFormat hardware_format;
    int rejected_format;
} MlDecoder;

typedef struct {
    int64_t token;
    int32_t width;
    int32_t height;
} MlFrame;

// Where one component of a picture in host memory lives. Sizes are in bytes.
typedef struct {
    const uint8_t *samples;
    int32_t stride;
    int32_t step;
    int32_t plane;
    int32_t offset;
} MlPlane;

typedef struct {
    MlPlane planes[3];
    int32_t halved_across;
    int32_t halved_down;
    int32_t bit_depth;
    int32_t padding; // unused low bits below each sample
    // H.273 codes, as signaled by the stream
    int32_t matrix;
    int32_t transfer;
    int32_t full_range;
} MlPicture;

static int fail(char *error, size_t size, const char *operation, int code) {
    char reason[AV_ERROR_MAX_STRING_SIZE];
    av_strerror(code, reason, sizeof(reason));
    snprintf(error, size, "%s: %s", operation, reason);
    return -1;
}

void ml_hw_close(MlDecoder *decoder) {
    if (!decoder) return;
    // WSL's D3D12 VA driver registers a thread-exit callback in
    // libd3d12core. VA termination can unload that code before the decoder
    // worker (or the thread that created it) exits. Keep only the already
    // loaded callback library mapped, never load a driver on native Linux.
    // The device, decoder and all GPU resources are still released below.
    if (decoder->hardware_format == AV_PIX_FMT_VAAPI) {
        void *core = dlopen("libd3d12core.so", RTLD_LAZY | RTLD_NOLOAD | RTLD_NODELETE);
        if (core) dlclose(core);
    }
    av_frame_free(&decoder->host);
    av_buffer_unref(&decoder->host_pool);
    av_frame_free(&decoder->latest);
    av_frame_free(&decoder->incoming);
    av_packet_free(&decoder->packet);
    avcodec_free_context(&decoder->codec);
    free(decoder);
}

// FFmpeg can call get_format again without the hardware format after a
// device initialization failure. Leave the software retry to the caller.
static enum AVPixelFormat hardware_only(AVCodecContext *context,
                                        const enum AVPixelFormat *formats) {
    MlDecoder *decoder = context->opaque;
    for (; *formats != AV_PIX_FMT_NONE; ++formats) {
        if (*formats == decoder->hardware_format) return *formats;
    }
    decoder->rejected_format = 1;
    return AV_PIX_FMT_NONE;
}

MlDecoder *ml_hw_open(const char *codec_name, const char *device_name,
                      const char *render_node,
                      char *error, size_t size) {
    // In particular, avcodec_find_decoder(AV_CODEC_ID_AV1) may choose dav1d,
    // which has no FFmpeg hwdevice path. Select the native decoder by name.
    const AVCodec *codec = avcodec_find_decoder_by_name(codec_name);
    if (!codec) {
        fail(error, size, "find native decoder", AVERROR_DECODER_NOT_FOUND);
        return NULL;
    }
    enum AVHWDeviceType device = av_hwdevice_find_type_by_name(device_name);
    enum AVPixelFormat format = AV_PIX_FMT_NONE;
    for (int i = 0; device != AV_HWDEVICE_TYPE_NONE; ++i) {
        const AVCodecHWConfig *config = avcodec_get_hw_config(codec, i);
        if (!config) break;
        if (config->device_type == device &&
            (config->methods & AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX)) {
            format = config->pix_fmt;
            break;
        }
    }
    if (format == AV_PIX_FMT_NONE) {
        fail(error, size, "no compatible FFmpeg hardware configuration", AVERROR(ENOSYS));
        return NULL;
    }

    MlDecoder *decoder = calloc(1, sizeof(*decoder));
    if (decoder) {
        decoder->codec = avcodec_alloc_context3(codec);
        decoder->packet = av_packet_alloc();
        decoder->incoming = av_frame_alloc();
        decoder->latest = av_frame_alloc();
        decoder->host = av_frame_alloc();
    }
    if (!decoder || !decoder->codec || !decoder->packet || !decoder->incoming ||
        !decoder->latest || !decoder->host) {
        fail(error, size, "allocate decoder", AVERROR(ENOMEM));
        ml_hw_close(decoder);
        return NULL;
    }
    decoder->hardware_format = format;
    AVCodecContext *context = decoder->codec;
    context->opaque = decoder;
    context->get_format = hardware_only;
    context->flags |= AV_CODEC_FLAG_LOW_DELAY;
    context->thread_count = 1;
    context->thread_type = 0;
    context->max_pixels = 8192LL * 8192;
    int status = av_hwdevice_ctx_create(&context->hw_device_ctx, device, render_node, NULL, 0);
    if (status < 0) {
        fail(error, size, "create hardware device", status);
        ml_hw_close(decoder);
        return NULL;
    }
    status = avcodec_open2(context, codec, NULL);
    if (status < 0) {
        fail(error, size, "open codec", status);
        ml_hw_close(decoder);
        return NULL;
    }
    return decoder;
}

// Only bitstream damage reported by send/receive is potentially transient.
// Setup, format negotiation and transfer errors require another backend.
static int packet_error(MlDecoder *decoder, char *error, size_t size,
                        const char *operation, int status) {
    fail(error, size, operation, status);
    if (status != AVERROR_INVALIDDATA) return -1;
    avcodec_flush_buffers(decoder->codec);
    return -2;
}

// Submit one complete Moonlight decode unit. Always drain the decoder to
// EAGAIN. Keep just the newest display frame so a burst causes only one
// download and color conversion.
int ml_hw_decode(MlDecoder *decoder, const uint8_t *input, size_t len,
                 int64_t token, MlFrame *frame, char *error, size_t size) {
    if (!len || len > INT_MAX - AV_INPUT_BUFFER_PADDING_SIZE)
        return fail(error, size, "invalid packet length", AVERROR(EINVAL));
    av_frame_unref(decoder->latest);
    AVPacket *packet = decoder->packet;
    int status = av_new_packet(packet, (int)len);
    if (status < 0) return fail(error, size, "allocate packet", status);
    // av_new_packet owns the zero padding required by FFmpeg's bit readers.
    memcpy(packet->data, input, len);
    packet->pts = token;
    decoder->rejected_format = 0;
    status = avcodec_send_packet(decoder->codec, packet);
    av_packet_unref(packet);
    if (decoder->rejected_format)
        return fail(error, size, "hardware rejected stream format", AVERROR(ENOSYS));
    if (status < 0) return packet_error(decoder, error, size, "submit packet", status);

    for (;;) {
        AVFrame *incoming = decoder->incoming;
        status = avcodec_receive_frame(decoder->codec, incoming);
        if (decoder->rejected_format)
            return fail(error, size, "hardware rejected stream format", AVERROR(ENOSYS));
        if (status == AVERROR(EAGAIN)) break;
        if (status < 0) return packet_error(decoder, error, size, "receive frame", status);
        if (incoming->format != decoder->hardware_format || !incoming->hw_frames_ctx) {
            av_frame_unref(incoming);
            return fail(error, size, "expected hardware frame", AVERROR_INVALIDDATA);
        }
        av_frame_unref(decoder->latest);
        av_frame_move_ref(decoder->latest, incoming);
    }
    if (!decoder->latest->hw_frames_ctx) return 0;
    frame->token = decoder->latest->pts;
    frame->width = decoder->latest->width;
    frame->height = decoder->latest->height;
    return 1;
}

// Describe where a pixel format keeps Y, Cb and Cr. Returns 0 for a format whose
// samples are not whole bytes or 16-bit words.
int ml_hw_layout(int format, MlPicture *picture) {
    const AVPixFmtDescriptor *layout = av_pix_fmt_desc_get(format);
    const uint64_t unsupported = AV_PIX_FMT_FLAG_BE | AV_PIX_FMT_FLAG_PAL | AV_PIX_FMT_FLAG_RGB |
                                 AV_PIX_FMT_FLAG_BITSTREAM | AV_PIX_FMT_FLAG_HWACCEL |
                                 AV_PIX_FMT_FLAG_FLOAT;
    if (!layout || layout->nb_components < 3 || layout->flags & unsupported ||
        layout->log2_chroma_w > 1 || layout->log2_chroma_h > 1) return 0;
    int depth = layout->comp[0].depth, shift = layout->comp[0].shift;
    int bytes = depth > 8 ? 2 : 1;
    for (int i = 0; i < 3; ++i) {
        const AVComponentDescriptor *component = &layout->comp[i];
        if (component->depth != depth || component->shift != shift ||
            component->offset % bytes || component->step % bytes) return 0;
        picture->planes[i].plane = component->plane;
        picture->planes[i].offset = component->offset;
        picture->planes[i].step = component->step;
    }
    // NVDEC stores 10-bit 4:4:4 in the high bits of a nominally 16-bit format.
    // Twelve bits hold everything a stream can contain.
    picture->bit_depth = FFMIN(depth, 12);
    picture->padding = shift + depth - picture->bit_depth;
    picture->halved_across = layout->log2_chroma_w;
    picture->halved_down = layout->log2_chroma_h;
    return 1;
}

// Copy the pending frame to host memory. The planes belong to the decoder and
// stay valid until its next call.
int ml_hw_download(MlDecoder *decoder, MlPicture *picture, char *error, size_t size) {
    AVFrame *source = decoder->latest;
    AVFrame *host = decoder->host;
    if (!source->hw_frames_ctx)
        return fail(error, size, "no pending frame", AVERROR(EINVAL));
    // Let FFmpeg allocate the transfer buffer once with the device's actual
    // padded size and software format. Its frames pool identifies that layout,
    // even when a stream renegotiates bit depth at the same visible size.
    if (!decoder->host_pool || decoder->host_pool->data != source->hw_frames_ctx->data ||
        host->width != source->width || host->height != source->height) {
        av_frame_unref(host);
        av_buffer_unref(&decoder->host_pool);
        decoder->host_pool = av_buffer_ref(source->hw_frames_ctx);
        if (!decoder->host_pool)
            return fail(error, size, "retain hardware pool", AVERROR(ENOMEM));
    }
    int status = av_hwframe_transfer_data(host, source, 0);
    if (status < 0) {
        status = fail(error, size, "download hardware frame", status);
    } else if (host->width != source->width || host->height != source->height) {
        status = fail(error, size, "inconsistent transfer size", AVERROR_INVALIDDATA);
    } else if (!ml_hw_layout(host->format, picture)) {
        const char *name = av_get_pix_fmt_name(host->format);
        snprintf(error, size, "unsupported pixel format %s", name ? name : "unknown");
        status = -1;
    } else {
        for (int i = 0; i < 3; ++i) {
            MlPlane *plane = &picture->planes[i];
            plane->samples = host->data[plane->plane] + plane->offset;
            plane->stride = host->linesize[plane->plane];
        }
        picture->matrix = source->colorspace;
        picture->transfer = source->color_trc;
        picture->full_range = source->color_range == AVCOL_RANGE_JPEG;
        status = 0;
    }
    if (status < 0) av_frame_unref(host);
    av_frame_unref(source);
    return status;
}
