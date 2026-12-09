/*
 * convertit-heif: decodes the primary image of a HEIC, HEIF or AVIF file for Convertit (#130).
 * See docs/architecture/heif-avif-decoding.md.
 *
 * Copyright (c) 2026 Convertit contributors. MIT licence: see LICENSE in Convertit's repository.
 *
 * Usage:
 *   convertit-heif.exe --version
 *   convertit-heif.exe --max-pixels N INPUT OUTPUT
 *
 * INPUT is read whole, up to MAX_INPUT_BYTES. OUTPUT must not exist: it is created, and
 * receives the decoded pixels, rotated, mirrored and cropped as the file says, then the
 * image's ICC profile, if it has one. Pixels are interleaved RGB or RGBA, row after row with
 * no padding, one byte per sample, or two little-endian bytes when "bits" is above 8. Samples
 * are always full range: libheif expands limited-range video levels while converting to RGB.
 *
 * One line of JSON goes to standard output. On success (exit 0):
 *   {"width":W,"height":H,"bits":B,"alpha":A,"premultiplied":P,"icc_bytes":N,
 *    "nclx":null|{"primaries":C,"transfer":T,"matrix":M},
 *    "images":I,"gain_map":G,"depth":D,"sequence":S,"from_sequence":Q}
 * When the file is refused (exit 1):
 *   {"error":"too_large"|"too_big_file"|"unreadable"|"unsupported"|"io","detail":"..."}
 * Wrong arguments exit 2 with nothing on standard output.
 *
 * Nothing is read but INPUT, and nothing is written but OUTPUT. A partly written OUTPUT is
 * deleted before a refusal is reported.
 */

#define WIN32_LEAN_AND_MEAN
#ifndef UNICODE
#define UNICODE
#endif
#ifndef _UNICODE
#define _UNICODE
#endif
#include <windows.h>

#include <fcntl.h>
#include <io.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <wchar.h>

#include <libheif/heif.h>
#include <libheif/heif_sequences.h>
#include <libheif/heif_security.h>
#include <dav1d/dav1d.h>
#include <libavcodec/version.h>

/* Convertit's own source limit (MAX_SOURCE_BYTES in image_convert.rs). */
#define MAX_INPUT_BYTES (256u * 1024u * 1024u)
/* Memory libheif may use for one decode: 100 megapixels of 16-bit RGBA is 800 MB. */
#define MAX_TOTAL_MEMORY (UINT64_C(2) * 1024 * 1024 * 1024)
/* The largest ICC profile kept. Real ones are a few kilobytes. */
#define MAX_ICC_BYTES (4u * 1024u * 1024u)

static const wchar_t *g_output; /* deleted on failure once created */
static HANDLE g_out = INVALID_HANDLE_VALUE;

/* Writes `text` as a JSON string body: printable ASCII kept, other bytes escaped, at most
   MAX_DETAIL bytes. Even if every byte needs a six-character escape, the JSON line
   stays under Convertit's 4 KiB limit. */
#define MAX_DETAIL 500
static void put_json_text(const char *text)
{
    const unsigned char *p = (const unsigned char *)text;
    for (int n = 0; p && *p && n < MAX_DETAIL; p++, n++) {
        if (*p == '"' || *p == '\\') {
            printf("\\%c", *p);
        } else if (*p >= 0x20 && *p < 0x7f) {
            putchar(*p);
        } else {
            printf("\\u%04x", *p);
        }
    }
}

static int refuse(const char *code, const char *detail)
{
    if (g_out != INVALID_HANDLE_VALUE) {
        CloseHandle(g_out);
        g_out = INVALID_HANDLE_VALUE;
        DeleteFileW(g_output);
    }
    printf("{\"error\":\"%s\",\"detail\":\"", code);
    put_json_text(detail);
    printf("\"}\n");
    fflush(stdout);
    return 1;
}

/* Maps a libheif error to Convertit's codes. */
static int refuse_heif(struct heif_error err)
{
    switch (err.code) {
    case heif_error_Unsupported_filetype:
    case heif_error_Unsupported_feature:
    case heif_error_Plugin_loading_error:
        return refuse("unsupported", err.message);
    case heif_error_Memory_allocation_error:
        return refuse("too_large", err.message);
    default:
        /* Security limits are reported as heif_suberror_Security_limit_exceeded. */
        if (err.subcode == heif_suberror_Security_limit_exceeded) {
            return refuse("too_large", err.message);
        }
        return refuse("unreadable", err.message);
    }
}

static int read_input(const wchar_t *path, uint8_t **data, size_t *size)
{
    HANDLE file = CreateFileW(path, GENERIC_READ, FILE_SHARE_READ, NULL, OPEN_EXISTING,
                              FILE_ATTRIBUTE_NORMAL | FILE_FLAG_SEQUENTIAL_SCAN, NULL);
    if (file == INVALID_HANDLE_VALUE) {
        return refuse("io", "the file could not be opened");
    }
    LARGE_INTEGER length;
    if (!GetFileSizeEx(file, &length)) {
        CloseHandle(file);
        return refuse("io", "the file size could not be read");
    }
    if (length.QuadPart > MAX_INPUT_BYTES) {
        CloseHandle(file);
        return refuse("too_big_file", "the file is larger than 256 MiB");
    }
    size_t total = (size_t)length.QuadPart;
    uint8_t *buffer = malloc(total ? total : 1);
    if (!buffer) {
        CloseHandle(file);
        return refuse("too_large", "out of memory reading the file");
    }
    size_t done = 0;
    while (done < total) {
        DWORD chunk = (DWORD)((total - done) > (1u << 24) ? (1u << 24) : (total - done));
        DWORD got = 0;
        if (!ReadFile(file, buffer + done, chunk, &got, NULL) || got == 0) {
            free(buffer);
            CloseHandle(file);
            return refuse("io", "the file could not be read whole");
        }
        done += got;
    }
    CloseHandle(file);
    *data = buffer;
    *size = total;
    return 0;
}

static int write_all(const void *data, size_t size)
{
    const uint8_t *p = data;
    while (size > 0) {
        DWORD chunk = (DWORD)(size > (1u << 24) ? (1u << 24) : size);
        DWORD put = 0;
        if (!WriteFile(g_out, p, chunk, &put, NULL) || put == 0) {
            return -1;
        }
        p += put;
        size -= put;
    }
    return 0;
}

/* Whether any auxiliary image of `handle`, other than alpha and depth, is a gain map. */
static int has_gain_map(const struct heif_image_handle *handle)
{
    int filter = LIBHEIF_AUX_IMAGE_FILTER_OMIT_ALPHA | LIBHEIF_AUX_IMAGE_FILTER_OMIT_DEPTH;
    int count = heif_image_handle_get_number_of_auxiliary_images(handle, filter);
    if (count <= 0) {
        return 0;
    }
    if (count > 64) {
        count = 64;
    }
    heif_item_id ids[64];
    count = heif_image_handle_get_list_of_auxiliary_image_IDs(handle, filter, ids, count);
    int found = 0;
    for (int i = 0; i < count && !found; i++) {
        struct heif_image_handle *aux = NULL;
        if (heif_image_handle_get_auxiliary_image_handle(handle, ids[i], &aux).code != heif_error_Ok) {
            continue;
        }
        const char *type = NULL;
        if (heif_image_handle_get_auxiliary_type(aux, &type).code == heif_error_Ok && type) {
            /* Apple's "urn:com:apple:photo:2020:aux:hdrgainmap", and others named alike. */
            found = strstr(type, "gainmap") != NULL || strstr(type, "gain-map") != NULL;
            heif_image_handle_release_auxiliary_type(aux, &type);
        }
        heif_image_handle_release(aux);
    }
    return found;
}

static void put_version(void)
{
    printf("convertit-heif 1\nlibheif %s\ndav1d %s\nlibavcodec %d.%d.%d\n", heif_get_version(),
           dav1d_version(), LIBAVCODEC_VERSION_MAJOR, LIBAVCODEC_VERSION_MINOR,
           LIBAVCODEC_VERSION_MICRO);
}

/* A context over `data` with Convertit's limits, or NULL after refusing. */
static struct heif_context *open_context(const uint8_t *data, size_t size,
                                         unsigned long long max_pixels)
{
    struct heif_context *ctx = heif_context_alloc();
    if (!ctx) {
        refuse("too_large", "out of memory");
        return NULL;
    }
    struct heif_security_limits *limits = heif_context_get_security_limits(ctx);
    limits->max_image_size_pixels = max_pixels;
    limits->max_total_memory = MAX_TOTAL_MEMORY;
    limits->max_color_profile_size = MAX_ICC_BYTES;
    struct heif_error err = heif_context_read_from_memory_without_copy(ctx, data, size, NULL);
    if (err.code != heif_error_Ok) {
        refuse_heif(err);
        return NULL;
    }
    return ctx;
}

int wmain(int argc, wchar_t **argv)
{
    /* The JSON line ends in a bare line feed, not a carriage return and line feed. */
    _setmode(_fileno(stdout), _O_BINARY);
    if (argc == 2 && wcscmp(argv[1], L"--version") == 0) {
        put_version();
        return 0;
    }
    if (argc != 5 || wcscmp(argv[1], L"--max-pixels") != 0) {
        fputs("usage: convertit-heif --max-pixels N INPUT OUTPUT | --version\n", stderr);
        return 2;
    }
    wchar_t *end = NULL;
    unsigned long long max_pixels = wcstoull(argv[2], &end, 10);
    /* libheif passes the limit to dav1d as an unsigned int, in which 0 means no limit. */
    if (!end || *end != L'\0' || max_pixels == 0 || max_pixels > 0xFFFFFFFFull) {
        fputs("--max-pixels must be a whole number from 1 to 4294967295\n", stderr);
        return 2;
    }
    const wchar_t *input = argv[3];
    g_output = argv[4];

    uint8_t *data = NULL;
    size_t size = 0;
    if (read_input(input, &data, &size)) {
        return 1;
    }

    heif_init(NULL);
    struct heif_context *ctx = open_context(data, size, max_pixels);
    if (!ctx) {
        return 1;
    }
    struct heif_error err;

    int images = heif_context_get_number_of_top_level_images(ctx);
    int sequence = heif_context_has_sequence(ctx);
    int gain_map = 0, depth = 0, from_sequence = 0;

    struct heif_decoding_options *options = heif_decoding_options_alloc();
    if (!options) {
        return refuse("too_large", "out of memory");
    }
    options->ignore_transformations = 0;
    options->convert_hdr_to_8bit = 0;
    options->ignore_sequence_editlist = 1;

    struct heif_image_handle *handle = NULL;
    struct heif_image *img = NULL;
    struct heif_image *coded = NULL; /* a sequence frame as coded: its depth and colours */
    int alpha = 0, bits = 8;
    if (images > 0) {
        err = heif_context_get_primary_image_handle(ctx, &handle);
        if (err.code != heif_error_Ok) {
            return refuse_heif(err);
        }
        int width = heif_image_handle_get_width(handle);
        int height = heif_image_handle_get_height(handle);
        if (width <= 0 || height <= 0) {
            return refuse("unreadable", "the image has no size");
        }
        if ((uint64_t)width * (uint64_t)height > max_pixels) {
            return refuse("too_large", "the image has more pixels than allowed");
        }
        alpha = heif_image_handle_has_alpha_channel(handle);
        int luma = heif_image_handle_get_luma_bits_per_pixel(handle);
        bits = luma > 8 ? 16 : 8;
        gain_map = has_gain_map(handle);
        depth = heif_image_handle_has_depth_image(handle);
        enum heif_chroma chroma = alpha ? (bits > 8 ? heif_chroma_interleaved_RRGGBBAA_LE
                                                    : heif_chroma_interleaved_RGBA)
                                        : (bits > 8 ? heif_chroma_interleaved_RRGGBB_LE
                                                    : heif_chroma_interleaved_RGB);
        err = heif_decode_image(handle, &img, heif_colorspace_RGB, chroma, options);
    } else if (sequence) {
        /* A sequence with no still image: its first frame, from the first visual track. */
        struct heif_track *track = heif_context_get_track(ctx, 0);
        if (!track) {
            return refuse("unreadable", "the file has no image and no visual track");
        }
        uint16_t tw = 0, th = 0;
        if (heif_track_get_image_resolution(track, &tw, &th).code != heif_error_Ok) {
            heif_track_release(track);
            return refuse("unreadable", "the track has no image size");
        }
        if ((uint64_t)tw * th > max_pixels) {
            heif_track_release(track);
            return refuse("too_large", "the image has more pixels than allowed");
        }
        alpha = heif_track_has_alpha_channel(track);
        from_sequence = 1;
        /* A frame's depth is known only once it is decoded, and converting it to 16-bit RGB
           would widen an 8-bit frame and drop its nclx. So the frame is decoded as coded first,
           then again to RGB at its own depth, from a second context because a track cannot
           rewind. Passthrough keeps the frame as coded: without it, libheif converts a frame
           whose nclx is not sRGB and tags it sRGB. */
        options->output_image_nclx_profile_passthrough = 1;
        err = heif_track_decode_next_image(track, &coded, heif_colorspace_undefined,
                                           heif_chroma_undefined, options);
        options->output_image_nclx_profile_passthrough = 0;
        heif_track_release(track);
        if (err.code != heif_error_Ok) {
            return refuse_heif(err);
        }
        int luma = heif_image_get_bits_per_pixel_range(coded, heif_channel_Y);
        if (luma < 0) {
            luma = heif_image_get_bits_per_pixel_range(coded, heif_channel_R);
        }
        if (luma < 8 || luma > 16) {
            return refuse("unsupported", "the frame has an unexpected bit depth");
        }
        bits = luma > 8 ? 16 : 8;
        struct heif_context *again = open_context(data, size, max_pixels);
        if (!again) {
            return 1;
        }
        track = heif_context_get_track(again, 0);
        if (!track) {
            return refuse("unreadable", "the file has no visual track");
        }
        enum heif_chroma chroma = alpha ? (bits > 8 ? heif_chroma_interleaved_RRGGBBAA_LE
                                                    : heif_chroma_interleaved_RGBA)
                                        : (bits > 8 ? heif_chroma_interleaved_RRGGBB_LE
                                                    : heif_chroma_interleaved_RGB);
        err = heif_track_decode_next_image(track, &img, heif_colorspace_RGB, chroma, options);
        heif_track_release(track);
    } else {
        return refuse("unreadable", "the file has no image");
    }
    if (err.code != heif_error_Ok) {
        return refuse_heif(err);
    }

    int width = heif_image_get_primary_width(img);
    int height = heif_image_get_primary_height(img);
    if (width <= 0 || height <= 0 || (uint64_t)width * (uint64_t)height > max_pixels) {
        return refuse("too_large", "the decoded image has more pixels than allowed");
    }
    int range = heif_image_get_bits_per_pixel_range(img, heif_channel_interleaved);
    if (bits == 8 ? range != 8 : (range <= 8 || range > 16)) {
        return refuse("unsupported", "the decoded image has an unexpected bit depth");
    }
    size_t channels = alpha ? 4 : 3;
    size_t row_bytes = (size_t)width * channels * (bits > 8 ? 2 : 1);
    size_t stride = 0;
    const uint8_t *plane = heif_image_get_plane_readonly2(img, heif_channel_interleaved, &stride);
    if (!plane || stride < row_bytes) {
        return refuse("unreadable", "the decoded image has no pixels");
    }

    /* The profile the decoded image carries: from the container, else the bitstream. */
    uint8_t *icc = NULL;
    size_t icc_bytes = 0;
    struct heif_color_profile_nclx *nclx = NULL;
    /* A sequence frame's description comes from the frame as coded: conversion to RGB does
       not keep its nclx. */
    const struct heif_image *described = coded ? coded : img;
    enum heif_color_profile_type profile = heif_image_get_color_profile_type(described);
    if (profile == heif_color_profile_type_prof || profile == heif_color_profile_type_rICC) {
        icc_bytes = heif_image_get_raw_color_profile_size(described);
        if (icc_bytes > MAX_ICC_BYTES) {
            return refuse("unreadable", "the colour profile is too large");
        }
        icc = malloc(icc_bytes ? icc_bytes : 1);
        if (!icc || heif_image_get_raw_color_profile(described, icc).code != heif_error_Ok) {
            return refuse("unreadable", "the colour profile could not be read");
        }
    }
    /* An image can carry both: the ICC profile describes the pixels, and nclx then only says
       how they were coded. Without a profile, nclx describes the colours. The decoded RGB image
       no longer carries the nclx it was converted with, so it comes from the image's
       properties, or from the sequence frame as coded. */
    struct heif_error nclx_err = handle ? heif_image_handle_get_nclx_color_profile(handle, &nclx)
                                        : heif_image_get_nclx_color_profile(coded, &nclx);
    if (nclx_err.code != heif_error_Ok) {
        nclx = NULL;
    }

    g_out = CreateFileW(g_output, GENERIC_WRITE, 0, NULL, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, NULL);
    if (g_out == INVALID_HANDLE_VALUE) {
        return refuse("io", "the output file could not be created");
    }
    for (int y = 0; y < height; y++) {
        if (write_all(plane + (size_t)y * stride, row_bytes)) {
            return refuse("io", "the output file could not be written");
        }
    }
    if (icc_bytes && write_all(icc, icc_bytes)) {
        return refuse("io", "the output file could not be written");
    }
    if (!CloseHandle(g_out)) {
        g_out = INVALID_HANDLE_VALUE;
        DeleteFileW(g_output);
        return refuse("io", "the output file could not be closed");
    }
    g_out = INVALID_HANDLE_VALUE;

    printf("{\"width\":%d,\"height\":%d,\"bits\":%d,\"alpha\":%s,\"premultiplied\":%s,"
           "\"icc_bytes\":%zu,\"nclx\":",
           width, height, range, alpha ? "true" : "false",
           heif_image_is_premultiplied_alpha(img) ? "true" : "false", icc_bytes);
    if (nclx) {
        /* The file's own range flag is left out: it describes the coded samples, and the RGB
           written is full range whatever it says. */
        printf("{\"primaries\":%d,\"transfer\":%d,\"matrix\":%d}",
               (int)nclx->color_primaries, (int)nclx->transfer_characteristics,
               (int)nclx->matrix_coefficients);
    } else {
        printf("null");
    }
    printf(",\"images\":%d,\"gain_map\":%s,\"depth\":%s,\"sequence\":%s,\"from_sequence\":%s}\n",
           images, gain_map ? "true" : "false", depth ? "true" : "false",
           sequence ? "true" : "false", from_sequence ? "true" : "false");
    fflush(stdout);
    /* The process ends here; Windows frees everything at once. */
    return 0;
}
