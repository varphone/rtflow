#ifndef RTFLOW_SHM_H
#define RTFLOW_SHM_H

#include <errno.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>
#include <time.h>
#include <sys/mman.h>
#include <sys/poll.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Prefix: rtfs_ (rtflow shared-memory). Protocol version 1.
 *
 * The ring lives in a memfd the server creates and passes to the producer
 * over a Unix socket (SCM_RIGHTS) together with two eventfds. Layouts here
 * are the stable ABI: little-endian, explicit offsets, reserved space for
 * future fields. Keep in sync with crates/rtflow-shm/src/protocol.rs. */

typedef struct rtfs_ring_header {
    uint32_t magic;              /* offset 0: 0x53465452 ('RTFS') */
    uint32_t version;            /* offset 4: 1 */
    uint32_t slot_count;         /* offset 8 */
    uint32_t slot_size;          /* offset 12: bytes per slot incl. header */
    uint32_t header_size;        /* offset 16: 4096 */
    uint32_t flags;              /* offset 20: reserved, 0 */
    uint64_t producer_seq;       /* offset 24: last committed seq (atomic) */
    uint64_t consumer_seq;       /* offset 32: last consumed seq (atomic) */
    uint64_t dropped_frames;     /* offset 40: producer-side drops (atomic) */
    uint64_t consumer_dropped;   /* offset 48: consumer-side rejects (atomic) */
    uint64_t heartbeat_ns;       /* offset 56: producer monotonic clock ns */
    uint8_t reserved[4032];
} rtfs_ring_header;

typedef struct rtfs_slot_header {
    uint64_t seq;                /* offset 0: commit marker (atomic release) */
    uint64_t pts_ns;             /* offset 8 */
    int64_t dts_ns;              /* offset 16 (valid when flag HAS_DTS) */
    uint32_t rtp_ts;             /* offset 24: 0 = server derives from pts */
    uint32_t len;                /* offset 28: payload byte length */
    uint8_t track_id;            /* offset 32 */
    uint8_t codec;               /* offset 33: wire codec id (see below) */
    uint8_t flags;               /* offset 34: bit0 keyframe, bit1 has_dts */
    uint8_t reserved8;           /* offset 35 */
    uint32_t reserved32[3];      /* offset 36..48 */
} rtfs_slot_header;

#define RTFS_MAGIC 0x53465452u
#define RTFS_VERSION 1u
#define RTFS_HEADER_SIZE 4096u
#define RTFS_SLOT_HEADER_SIZE 48u
#define RTFS_FLAG_KEYFRAME 0x01u
#define RTFS_FLAG_HAS_DTS 0x02u

/* Wire codec ids (stable): 1 h264, 2 h265, 3 aac, 4 pcma, 5 pcmu, 6 opus,
 * 7 vp8, 8 vp9, 9 mp3, 10 g726-16, 11 g726-24, 12 g726-32, 13 g726-40,
 * 14 g722, 15 av1, 16 jpeg, 17 h263, 18 mpeg4, 19 ac3, 20 eac3,
 * 21 text. */

/* Handshake reply status codes. */
#define RTFS_OK 0
#define RTFS_BUSY (-1)
#define RTFS_NO_MOUNT (-2)
#define RTFS_BAD_VERSION (-3)
#define RTFS_MISMATCH (-4) /* described tracks != configured (static mode) */
/* Local/protocol errors (never sent by the server as handshake status). */
#define RTFS_PROTOCOL_ERROR (-100) /* malformed reply: bad magic/geometry/fd count */
#define RTFS_BAD_ARG (-101)        /* invalid argument (path, track count, NULL) */

/* One track descriptor in a handshake describe blob (24 bytes, LE fields
 * in declaration order). width/height 0 = unspecified, fps 0/0 = unspecified. */
typedef struct rtfs_track_desc {
    uint8_t track_id;
    uint8_t codec;      /* wire codec id */
    uint8_t channels;   /* 0 = unspecified */
    uint8_t reserved8;
    uint32_t clock_rate;
    uint32_t width;
    uint32_t height;
    uint32_t fps_num;
    uint32_t fps_den;
} rtfs_track_desc;

/* ABI layout guards: fail compilation if a platform pads these structs
 * differently from the mirrored Rust protocol layout. */
#ifdef __cplusplus
#define RTFS_STATIC_ASSERT(cond, msg) static_assert(cond, msg)
#else
#define RTFS_STATIC_ASSERT(cond, msg) _Static_assert(cond, msg)
#endif
RTFS_STATIC_ASSERT(sizeof(rtfs_ring_header) == 4096, "ring header must be 4096 bytes");
RTFS_STATIC_ASSERT(sizeof(rtfs_slot_header) == 48, "slot header must be 48 bytes");
RTFS_STATIC_ASSERT(sizeof(rtfs_track_desc) == 24, "track desc must be 24 bytes");
RTFS_STATIC_ASSERT(offsetof(rtfs_ring_header, producer_seq) == 24, "producer_seq offset");
RTFS_STATIC_ASSERT(offsetof(rtfs_ring_header, consumer_seq) == 32, "consumer_seq offset");
RTFS_STATIC_ASSERT(offsetof(rtfs_slot_header, seq) == 0, "slot seq offset");
RTFS_STATIC_ASSERT(offsetof(rtfs_slot_header, pts_ns) == 8, "slot pts offset");
RTFS_STATIC_ASSERT(offsetof(rtfs_slot_header, len) == 28, "slot len offset");
RTFS_STATIC_ASSERT(offsetof(rtfs_slot_header, track_id) == 32, "slot track offset");

/* rtfs_push() results. */
#define RTFS_PUSH_ACCEPTED 0
#define RTFS_PUSH_FULL 1     /* ring full: frame dropped, seq not consumed */
#define RTFS_PUSH_TOO_LARGE 2 /* payload exceeds slot capacity */

typedef struct rtfs_producer {
    void *map;
    size_t map_len;
    int data_ev;   /* eventfd: producer writes, server reads */
    int space_ev;  /* eventfd: server writes, producer polls/reads */
    int sock;
    uint64_t next_seq;
    uint32_t slot_count;
    uint32_t slot_size;
} rtfs_producer;

typedef struct rtfs_frame {
    uint8_t track_id;
    uint8_t codec;        /* wire codec id */
    uint8_t keyframe;     /* nonzero if keyframe */
    uint8_t has_dts;      /* nonzero if dts_ns is valid */
    uint32_t rtp_ts;      /* 0 = server derives from pts_ns */
    uint64_t pts_ns;
    int64_t dts_ns;
    const void *data;
    uint32_t len;
} rtfs_frame;

static inline uint32_t rtfs_rd32(const void *buf, size_t off) {
    uint32_t v; memcpy(&v, (const char *)buf + off, 4); return v;
}
static inline void rtfs_wr32(void *buf, size_t off, uint32_t v) {
    memcpy((char *)buf + off, &v, 4);
}

static inline int rtfs_send_all(int fd, const void *buf, size_t len) {
    const unsigned char *p = (const unsigned char *)buf;
    size_t done = 0;
    while (done < len) {
        ssize_t n = send(fd, p + done, len - done, 0);
        if (n < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        if (n == 0) return -1;
        done += (size_t)n;
    }
    return 0;
}

static inline void rtfs_close_fds(int *fds, int n) {
    for (int i = 0; i < n; i++) {
        if (fds[i] >= 0) close(fds[i]);
    }
}

/* Connect to the server socket for `mount_path`, receive ring fds and map
 * the ring. When `tracks` is non-NULL, declares the stream format in the
 * handshake: on dynamic mounts it becomes the mount description for this
 * session (format changes = reconnect with a new description); on static
 * mounts it must match the configured tracks or RTFS_MISMATCH is returned.
 * Returns RTFS_OK (0), a negative handshake status, RTFS_PROTOCOL_ERROR /
 * RTFS_BAD_ARG for local validation failures, or -1 on OS error (a 10s
 * socket timeout bounds the whole handshake). */
static inline int rtfs_connect_ex(const char *socket_path, const char *mount_path,
                                  const rtfs_track_desc *tracks, uint32_t ntracks,
                                  rtfs_producer *out) {
    if (!out) return RTFS_BAD_ARG;
    /* Zero first: every failure below leaves a safe-to-close struct. */
    memset(out, 0, sizeof(*out));
    out->sock = -1; out->data_ev = -1; out->space_ev = -1;
    if (!socket_path || !mount_path) return RTFS_BAD_ARG;
    size_t mount_len = strlen(mount_path);
    if (mount_len == 0 || mount_len > 1024) return RTFS_BAD_ARG;
    if (tracks && (ntracks == 0 || ntracks > 8)) return RTFS_BAD_ARG;
    int sock = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if (sock < 0) return -1;
    struct sockaddr_un addr; memset(&addr, 0, sizeof(addr));
    addr.sun_family = AF_UNIX;
    if (strlen(socket_path) >= sizeof(addr.sun_path)) { close(sock); return RTFS_BAD_ARG; }
    memcpy(addr.sun_path, socket_path, strlen(socket_path));
    if (connect(sock, (struct sockaddr *)&addr, sizeof(addr)) != 0) { close(sock); return -1; }
    struct timeval tv; tv.tv_sec = 10; tv.tv_usec = 0;
    setsockopt(sock, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof(tv));
    setsockopt(sock, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof(tv));
    unsigned char req[16]; memset(req, 0, sizeof(req));
    rtfs_wr32(req, 0, 0x48535452u); /* 'RTSH' */
    rtfs_wr32(req, 4, RTFS_VERSION);
    rtfs_wr32(req, 8, (uint32_t)mount_len);
    if (tracks) rtfs_wr32(req, 12, 1u); /* HANDSHAKE_FLAG_DESCRIBE */
    if (rtfs_send_all(sock, req, sizeof(req)) != 0) { close(sock); return -1; }
    if (rtfs_send_all(sock, mount_path, mount_len) != 0) { close(sock); return -1; }
    if (tracks) {
        unsigned char blob_hdr[4];
        uint16_t cnt = (uint16_t)ntracks;
        memcpy(blob_hdr, &cnt, 2); memset(blob_hdr + 2, 0, 2);
        if (rtfs_send_all(sock, blob_hdr, sizeof(blob_hdr)) != 0) { close(sock); return -1; }
        if (ntracks && rtfs_send_all(sock, tracks, ntracks * sizeof(rtfs_track_desc)) != 0) { close(sock); return -1; }
    }
    unsigned char resp[64];
    int fds[3] = { -1, -1, -1 };
    int nfd = 0;
    size_t got = 0;
    while (got < 24) {
        char ctrl[CMSG_SPACE(3 * sizeof(int))];
        struct iovec iov = { .iov_base = resp + got, .iov_len = sizeof(resp) - got };
        struct msghdr msg; memset(&msg, 0, sizeof(msg));
        msg.msg_iov = &iov; msg.msg_iovlen = 1;
        msg.msg_control = ctrl; msg.msg_controllen = sizeof(ctrl);
        ssize_t n;
        do { n = recvmsg(sock, &msg, 0); } while (n < 0 && errno == EINTR);
        if (n <= 0) { rtfs_close_fds(fds, nfd); close(sock); return -1; }
        if (nfd == 0) {
            for (struct cmsghdr *c = CMSG_FIRSTHDR(&msg); c; c = CMSG_NXTHDR(&msg, c)) {
                if (c->cmsg_level != SOL_SOCKET || c->cmsg_type != SCM_RIGHTS) continue;
                if (c->cmsg_len < CMSG_LEN(0)) {
                    rtfs_close_fds(fds, nfd); close(sock); return RTFS_PROTOCOL_ERROR;
                }
                int cnt = (int)((c->cmsg_len - CMSG_LEN(0)) / sizeof(int));
                int *data = (int *)CMSG_DATA(c);
                for (int i = 3; i < cnt; i++) close(data[i]); /* never overflow fds[3] */
                if (cnt > 3) {
                    for (int i = 0; i < 3; i++) close(data[i]);
                    close(sock); return RTFS_PROTOCOL_ERROR;
                }
                for (int i = 0; i < cnt; i++) fds[i] = data[i];
                nfd = cnt;
            }
        }
        got += (size_t)n;
    }
    if (rtfs_rd32(resp, 0) != 0x48535452u) {
        rtfs_close_fds(fds, nfd); close(sock); return RTFS_PROTOCOL_ERROR;
    }
    int status = (int)rtfs_rd32(resp, 8);
    if (status != RTFS_OK) { rtfs_close_fds(fds, nfd); close(sock); return status; }
    if (nfd != 3) { rtfs_close_fds(fds, nfd); close(sock); return RTFS_PROTOCOL_ERROR; }
    uint32_t slot_count = rtfs_rd32(resp, 12);
    uint32_t slot_size = rtfs_rd32(resp, 16);
    uint32_t header_size = rtfs_rd32(resp, 20);
    uint64_t total64 = (uint64_t)header_size + (uint64_t)slot_count * (uint64_t)slot_size;
    if (header_size != RTFS_HEADER_SIZE || slot_count == 0 || slot_count > 1024 ||
        slot_size < 64 || (slot_size % 8u) != 0 || total64 > 256u * 1024u * 1024u) {
        rtfs_close_fds(fds, nfd); close(sock); return RTFS_PROTOCOL_ERROR;
    }
    size_t total = (size_t)total64;
    void *map = mmap(NULL, total, PROT_READ | PROT_WRITE, MAP_SHARED, fds[0], 0);
    if (map == MAP_FAILED) { rtfs_close_fds(fds, nfd); close(sock); return -1; }
    rtfs_ring_header *h = (rtfs_ring_header *)map;
    if (__atomic_load_n(&h->magic, __ATOMIC_ACQUIRE) != RTFS_MAGIC || h->version != RTFS_VERSION ||
        h->slot_count != slot_count || h->slot_size != slot_size || h->header_size != header_size) {
        munmap(map, total); rtfs_close_fds(fds, nfd); close(sock); return RTFS_PROTOCOL_ERROR;
    }
    out->map = map; out->map_len = total; out->sock = sock;
    out->data_ev = fds[1]; out->space_ev = fds[2];
    out->slot_count = slot_count; out->slot_size = slot_size;
    uint64_t last_seq = __atomic_load_n(&h->producer_seq, __ATOMIC_ACQUIRE);
    out->next_seq = (last_seq == 0xFFFFFFFFFFFFFFFFull) ? 1 : last_seq + 1;
    return RTFS_OK;
}

/* Connect without declaring a description (static mounts). */
static inline int rtfs_connect(const char *socket_path, const char *mount_path, rtfs_producer *out) {
    return rtfs_connect_ex(socket_path, mount_path, NULL, 0, out);
}

/* Commit one frame into the next ring slot. RTFS_PUSH_* result; -1 on OS
 * error (eventfd write failure). Never blocks and never overwrites an
 * unconsumed slot. */
static inline int rtfs_push(rtfs_producer *p, const rtfs_frame *frame) {
    if (!p || !frame || !p->map || p->map == MAP_FAILED || p->slot_count == 0) return -1;
    if (frame->len > 0 && !frame->data) return -1;
    rtfs_ring_header *h = (rtfs_ring_header *)p->map;
    /* Heartbeat on every attempt: age measures producer-loop liveness. */
    {
        struct timespec ts; clock_gettime(CLOCK_MONOTONIC, &ts);
        __atomic_store_n(&h->heartbeat_ns, (uint64_t)ts.tv_sec * 1000000000ull + (uint64_t)ts.tv_nsec, __ATOMIC_RELAXED);
    }
    uint32_t capacity = p->slot_size - RTFS_SLOT_HEADER_SIZE;
    if (frame->len > capacity) {
        __atomic_fetch_add(&h->dropped_frames, 1, __ATOMIC_RELAXED);
        return RTFS_PUSH_TOO_LARGE;
    }
    uint64_t consumer = __atomic_load_n(&h->consumer_seq, __ATOMIC_ACQUIRE);
    if (consumer == 0xFFFFFFFFFFFFFFFFull) consumer = 0; /* epoch reset */
    uint64_t seq = p->next_seq;
    if (seq - consumer > p->slot_count) {
        __atomic_fetch_add(&h->dropped_frames, 1, __ATOMIC_RELAXED);
        return RTFS_PUSH_FULL;
    }
    uint32_t idx = (uint32_t)((seq - 1) % p->slot_count);
    char *slotp = (char *)p->map + h->header_size + (size_t)idx * p->slot_size;
    rtfs_slot_header *s = (rtfs_slot_header *)slotp;
    memcpy(slotp + RTFS_SLOT_HEADER_SIZE, frame->data, frame->len);
    __atomic_store_n(&s->pts_ns, frame->pts_ns, __ATOMIC_RELAXED);
    __atomic_store_n(&s->dts_ns, frame->dts_ns, __ATOMIC_RELAXED);
    __atomic_store_n(&s->rtp_ts, frame->rtp_ts, __ATOMIC_RELAXED);
    __atomic_store_n(&s->len, frame->len, __ATOMIC_RELAXED);
    s->track_id = frame->track_id;
    s->codec = frame->codec;
    s->flags = (frame->keyframe ? RTFS_FLAG_KEYFRAME : 0) | (frame->has_dts ? RTFS_FLAG_HAS_DTS : 0);
    s->reserved8 = 0;
    s->reserved32[0] = s->reserved32[1] = s->reserved32[2] = 0;
    __atomic_store_n(&s->seq, seq, __ATOMIC_RELEASE);
    __atomic_store_n(&h->producer_seq, seq, __ATOMIC_RELEASE);
    p->next_seq = (seq == 0xFFFFFFFFFFFFFFFFull) ? 1 : seq + 1;
    uint64_t one = 1;
    ssize_t w = write(p->data_ev, &one, sizeof(one));
    (void)w;
    return RTFS_PUSH_ACCEPTED;
}

/* Wait (up to timeout_ms, -1 = forever) for the consumer to free a slot.
 * Returns 1 when a space signal was consumed, 0 on timeout, -1 on error. */
static inline int rtfs_wait_space(rtfs_producer *p, int timeout_ms) {
    if (!p) return -1;
    struct pollfd pfd = { .fd = p->space_ev, .events = POLLIN, .revents = 0 };
    int r;
    do { r = poll(&pfd, 1, timeout_ms); } while (r < 0 && errno == EINTR);
    if (r < 0) return -1;
    if (r == 0) return 0;
    uint64_t v = 0;
    ssize_t n = read(p->space_ev, &v, sizeof(v));
    return n == (ssize_t)sizeof(v) ? 1 : -1;
}

/* Release mappings and fds (the socket close also ends the session). */
static inline void rtfs_close(rtfs_producer *p) {
    if (!p) return;
    if (p->map && p->map != MAP_FAILED) munmap(p->map, p->map_len);
    if (p->data_ev > 0) close(p->data_ev);
    if (p->space_ev > 0) close(p->space_ev);
    if (p->sock > 0) close(p->sock);
    memset(p, 0, sizeof(*p));
}

#ifdef __cplusplus
}
#endif

#endif /* RTFLOW_SHM_H */
