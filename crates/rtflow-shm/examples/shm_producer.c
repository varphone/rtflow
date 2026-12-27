/* Minimal rtflow-shm producer: streams Annex-B frames from a file into a
 * server-owned shared-memory ring. No rtflow linkage required — the whole
 * client side is the single header ../include/rtflow_shm.h.
 *
 * Usage: shm_producer <socket> <mount> <annexb-file> [fps] [h264|h265] [width height]
 * With width/height the format is declared in the handshake (rtfs_connect_ex);
 * AU splitting: new access unit at AUD NAL or slice NAL with first_mb == 0
 * (h264) / first_slice_segment_in_pic (h265). Frames loop forever at the
 * target fps; Ctrl-C stops. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#include "../include/rtflow_shm.h"

typedef struct { size_t off; size_t len; int keyframe; } au_t;

static int nal_type(const unsigned char *p, size_t remain, int is265, size_t *hdr_len) {
    if (remain < 3) return -1;
    if (p[0] == 0 && p[1] == 0 && p[2] == 1) { *hdr_len = 3; }
    else if (remain >= 4 && p[0] == 0 && p[1] == 0 && p[2] == 0 && p[3] == 1) { *hdr_len = 4; }
    else return -1;
    if (remain <= *hdr_len) return -1; /* no room for the NAL header byte */
    if (is265) return (p[*hdr_len] >> 1) & 0x3F;
    return p[*hdr_len] & 0x1F;
}

static int au_starts(const unsigned char *p, size_t remain, int is265) {
    size_t hdr = 0;
    int t = nal_type(p, remain, is265, &hdr);
    if (t < 0) return 0;
    if (!is265 && t == 9) return 1;   /* AUD */
    if (is265 && t == 35) return 1;   /* AUD */
    size_t payload = hdr + (is265 ? 2 : 1);
    if (payload >= remain) return 0;
    unsigned char b = p[payload];
    if (!is265) {
        if (t == 1 || t == 5) return (b >> 7) & 1; /* first_mb_in_slice == 0 */
        return 0;
    }
    if (t == 19 || t == 20 || t == 21) return (b >> 7) & 1; /* first slice */
    return 0;
}

static int nal_is_idr(const unsigned char *p, size_t remain, int is265) {
    size_t hdr = 0;
    int t = nal_type(p, remain, is265, &hdr);
    if (!is265) return t == 5;
    return t == 19 || t == 20 || t == 21;
}

static void sleep_until(struct timespec *target) {
    clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, target, NULL);
}

int main(int argc, char **argv) {
    if (argc < 4) { fprintf(stderr, "usage: %s <socket> <mount> <annexb-file> [fps] [h264|h265] [width height]\n", argv[0]); return 2; }
    const char *socket_path = argv[1];
    const char *mount = argv[2];
    int fps = argc > 4 ? atoi(argv[4]) : 25;
    int is265 = argc > 5 && strcmp(argv[5], "h265") == 0;
    if (fps <= 0) fps = 25;
    FILE *f = fopen(argv[3], "rb");
    if (!f) { perror("fopen"); return 1; }
    fseek(f, 0, SEEK_END); long flen = ftell(f); fseek(f, 0, SEEK_SET);
    if (flen < 0) { fprintf(stderr, "ftell failed\n"); return 1; }
    unsigned char *buf = malloc(flen > 0 ? (size_t)flen : 1);
    if (!buf) { perror("malloc"); return 1; }
    if (fread(buf, 1, (size_t)flen, f) != (size_t)flen) { fprintf(stderr, "short read\n"); return 1; }
    fclose(f);
    /* Split into access units. */
    size_t cap = 1024, nau = 0;
    au_t *aus = malloc(cap * sizeof(au_t));
    if (!aus) { perror("malloc"); return 1; }
    size_t au_start = 0; int au_key = 0; int started = 0;
    for (size_t i = 0; i + 4 < (size_t)flen; i++) {
        size_t hdr = 0;
        if (nal_type(buf + i, (size_t)flen - i, is265, &hdr) < 0) continue;
        (void)hdr;
        if (au_starts(buf + i, (size_t)flen - i, is265)) {
            if (started) {
                if (nau == cap) { cap *= 2; au_t *tmp = realloc(aus, cap * sizeof(au_t)); if (!tmp) { perror("realloc"); return 1; } aus = tmp; }
                aus[nau++] = (au_t){ au_start, i - au_start, au_key };
            }
            au_start = i; au_key = 0; started = 1;
        }
        if (nal_is_idr(buf + i, (size_t)flen - i, is265)) au_key = 1;
    }
    if (started && au_start < (size_t)flen) {
        if (nau == cap) { cap *= 2; au_t *tmp = realloc(aus, cap * sizeof(au_t)); if (!tmp) { perror("realloc"); return 1; } aus = tmp; }
        aus[nau++] = (au_t){ au_start, (size_t)flen - au_start, au_key };
    }
    if (nau == 0) { fprintf(stderr, "no access units found\n"); return 1; }
    rtfs_producer prod;
    int rc;
    if (argc > 7) {
        rtfs_track_desc t = { 0 };
        t.track_id = 0;
        t.codec = is265 ? 2 : 1;
        t.clock_rate = 90000;
        t.width = (uint32_t)atoi(argv[6]);
        t.height = (uint32_t)atoi(argv[7]);
        t.fps_num = (uint32_t)fps;
        t.fps_den = 1;
        rc = rtfs_connect_ex(socket_path, mount, &t, 1, &prod);
    } else {
        rc = rtfs_connect(socket_path, mount, &prod);
    }
    if (rc != RTFS_OK) { fprintf(stderr, "rtfs_connect failed: %d\n", rc); return 1; }
    uint8_t wire = is265 ? 2 : 1;
    struct timespec t0; clock_gettime(CLOCK_MONOTONIC, &t0);
    uint64_t frame_idx = 0, pushed = 0, dropped = 0;
    for (;;) {
        au_t *au = &aus[frame_idx % nau];
        rtfs_frame fr = { 0 };
        fr.track_id = 0; fr.codec = wire; fr.keyframe = (uint8_t)au->keyframe;
        fr.pts_ns = frame_idx * 1000000000ull / (uint64_t)fps;
        fr.data = buf + au->off; fr.len = (uint32_t)au->len;
        int r = rtfs_push(&prod, &fr);
        if (r == RTFS_PUSH_FULL) { dropped++; rtfs_wait_space(&prod, 5); continue; }
        if (r != RTFS_PUSH_ACCEPTED) { fprintf(stderr, "push result %d (len %zu)\n", r, au->len); }
        pushed++; frame_idx++;
        struct timespec target = t0;
        uint64_t ns = frame_idx * 1000000000ull / (uint64_t)fps;
        target.tv_sec += (time_t)(ns / 1000000000ull);
        target.tv_nsec += (long)(ns % 1000000000ull);
        if (target.tv_nsec >= 1000000000L) { target.tv_sec++; target.tv_nsec -= 1000000000L; }
        sleep_until(&target);
        if (pushed % 120 == 0) fprintf(stderr, "pushed %llu dropped %llu\n", (unsigned long long)pushed, (unsigned long long)dropped);
    }
}
