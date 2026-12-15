/*
 * frame-display-camgrab: lend Frame Display the Arcturus colour cameras' pictures.
 *
 * SteamVR's XRService runs the camera module's two colour cameras for Room View the whole time
 * the headset is worn. This borrows the buffers it fills (pidfd_getfd), and follows the kernel's
 * v4l2_dqbuf tracepoint, which says which buffer XRService has just been handed whole. It never
 * opens a camera for streaming and never writes to a buffer: Room View and the Arcturus app go on
 * as they were.
 *
 * Both need privileges: CAP_SYS_PTRACE (ptrace_scope 1 keeps pidfd_getfd from another process,
 * even one of the same user), CAP_PERFMON (the tracepoint) and CAP_DAC_READ_SEARCH (the
 * tracepoint's root-only format file). They come from file capabilities, set once with sudo
 * (packaging/frame/camera-permission.sh). Once the buffers and the tracepoint are open they are
 * given up for good, before anything is sent.
 *
 *   frame-display-camgrab           fd 3: a SOCK_SEQPACKET socket from Frame Display
 *   frame-display-camgrab --probe   print the cameras XRService runs (needs no privileges)
 *
 * On fd 3 it sends one cg_hello, with the buffers' descriptors attached (SCM_RIGHTS: camera 0's,
 * then camera 1's), then a cg_frame for every new picture, until the socket closes or XRService
 * goes. If it can't set up it sends a cg_error instead and exits 1. Layouts: frame/src/camera.rs.
 *
 * Only a process of our own user named XRService is looked at: the privileges never reach
 * anybody else's process.
 */
#define _GNU_SOURCE

#include "vendor/tp.h"
#include "vendor/xrcams.h"

#include <errno.h>
#include <linux/capability.h>
#include <poll.h>
#include <signal.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#ifndef CAP_PERFMON
#define CAP_PERFMON 38
#endif
#ifndef SYS_pidfd_open
#define SYS_pidfd_open 434
#endif
#ifndef SYS_pidfd_getfd
#define SYS_pidfd_getfd 438
#endif

#define SOCK_FD 3
#define MAX_BUFS 32

struct cg_cam {
    uint32_t width;       /* the format's width (2464 at full size) */
    uint32_t height;      /* luma rows */
    uint32_t pitch;       /* bytes a row, luma and chroma alike */
    uint32_t valid_width; /* pixels a row that carry picture (1972 at full size) */
    uint32_t nbuf;        /* descriptors attached for this camera, in V4L2 index order */
    uint32_t minor;       /* the video node's minor, as the tracepoint names it */
    uint64_t plane_size;  /* bytes in each buffer */
    char sensor[48];      /* media entity, e.g. "arcimx616 0-001a" */
};

struct cg_hello {
    char magic[8]; /* "FDCAM001" */
    uint32_t version;
    uint32_t ncams;          /* 2: left, right */
    struct cg_cam cam[2];
};

struct cg_frame {
    uint32_t eye;   /* 0 left, 1 right */
    uint32_t index; /* which buffer */
    uint32_t seq;   /* V4L2's count of the camera's frames */
    uint32_t reserved;
    uint64_t time_ns; /* CLOCK_MONOTONIC, when XRService was handed it */
};

struct cg_error {
    char magic[8]; /* "FDCAMERR" */
    char text[248];
};

static int fail(const char *fmt, ...) __attribute__((format(printf, 1, 2)));

static int fail(const char *fmt, ...)
{
    struct cg_error e;
    memset(&e, 0, sizeof(e));
    memcpy(e.magic, "FDCAMERR", 8);
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(e.text, sizeof(e.text), fmt, ap);
    va_end(ap);
    fprintf(stderr, "frame-display-camgrab: %s\n", e.text);
    send(SOCK_FD, &e, sizeof(e), MSG_NOSIGNAL | MSG_DONTWAIT);
    return 1;
}

static uint64_t effective_caps(void)
{
    struct __user_cap_header_struct h = {_LINUX_CAPABILITY_VERSION_3, 0};
    struct __user_cap_data_struct d[2];
    if (syscall(SYS_capget, &h, d) < 0)
        return 0;
    return d[0].effective | (uint64_t)d[1].effective << 32;
}

static const uint64_t NEEDED = 1ull << CAP_SYS_PTRACE | 1ull << CAP_PERFMON | 1ull << CAP_DAC_READ_SEARCH;

static bool drop_caps(void)
{
    struct __user_cap_header_struct h = {_LINUX_CAPABILITY_VERSION_3, 0};
    struct __user_cap_data_struct d[2];
    memset(d, 0, sizeof(d));
    if (syscall(SYS_capset, &h, d) < 0)
        return false;
    prctl(PR_CAP_AMBIENT, PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0);
    prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
    return effective_caps() == 0;
}

/* The real uid of a process, or -1. */
static long process_uid(pid_t pid)
{
    char path[64], line[256];
    snprintf(path, sizeof(path), "/proc/%d/status", pid);
    FILE *f = fopen(path, "r");
    if (!f)
        return -1;
    long uid = -1;
    while (fgets(line, sizeof(line), f))
        if (sscanf(line, "Uid: %ld", &uid) == 1)
            break;
    fclose(f);
    return uid;
}

static bool is_colour(const xr_camera_t *c)
{
    return c->pixfmt == V4L2_PIX_FMT_NV12 && strstr(c->sensor, "imx616");
}

/* The colour cameras, left first: the module's sensor at 0-001a is the left one (XRService's log
 * names them); without that name, the one on the lower node. */
static int colour_pair(xr_state_t *st, const xr_camera_t *out[2])
{
    out[0] = out[1] = NULL;
    for (int i = 0; i < st->ncameras; ++i) {
        const xr_camera_t *c = &st->cameras[i];
        if (!is_colour(c))
            continue;
        if (!out[0])
            out[0] = c;
        else if (!out[1])
            out[1] = c;
    }
    if (!out[0] || !out[1])
        return 0;
    if (strstr(out[1]->sensor, "001a") ||
        (!strstr(out[0]->sensor, "001a") && out[1]->node < out[0]->node)) {
        const xr_camera_t *t = out[0];
        out[0] = out[1];
        out[1] = t;
    }
    return 2;
}

static void describe(const xr_camera_t *c, struct cg_cam *o)
{
    xr_layout_t lay;
    xr_camera_layout(c, &lay);
    memset(o, 0, sizeof(*o));
    o->width = c->width;
    o->height = lay.height;
    o->pitch = lay.pitch;
    o->valid_width = lay.width;
    o->nbuf = (uint32_t)c->nqbuf;
    o->minor = c->minor;
    o->plane_size = c->planesize[0];
    snprintf(o->sensor, sizeof(o->sensor), "%s", c->sensor);
}

static int probe(void)
{
    static xr_state_t st;
    char why[512] = "";
    if (!xr_discover(&st, "XRService", why, sizeof(why))) {
        fprintf(stderr, "%s\n", why);
        return 1;
    }
    xr_print(&st, stdout);
    const xr_camera_t *pair[2];
    if (colour_pair(&st, pair) != 2) {
        printf("\ncolour cameras: not running (they run while the headset is worn)\n");
        return 0;
    }
    for (int eye = 0; eye < 2; ++eye) {
        struct cg_cam c;
        describe(pair[eye], &c);
        printf("\n%s: %s %s, %ux%u, pitch %u, %u valid a row, %u buffers of %llu bytes, minor %u",
               eye ? "right" : "left", pair[eye]->path, c.sensor, c.width, c.height, c.pitch,
               c.valid_width, c.nbuf, (unsigned long long)c.plane_size, c.minor);
    }
    printf("\n");
    return 0;
}

struct run {
    tp_event_t dqbuf;
    int f_minor, f_index, f_seq;
    unsigned minor[2];
    unsigned nbuf[2];
    bool gone;
};

static void on_sample(void *ctx, const tp_sample_t *s)
{
    struct run *r = ctx;
    const int64_t minor = tp_get(s->ev, r->f_minor, s->raw, s->rawlen);
    const int64_t index = tp_get(s->ev, r->f_index, s->raw, s->rawlen);
    for (uint32_t eye = 0; eye < 2; ++eye) {
        if ((int64_t)r->minor[eye] != minor || index < 0 || index >= (int64_t)r->nbuf[eye])
            continue;
        struct cg_frame f = {
            .eye = eye,
            .index = (uint32_t)index,
            .seq = (uint32_t)tp_get(s->ev, r->f_seq, s->raw, s->rawlen),
            .time_ns = s->time,
        };
        /* Frame Display not keeping up: drop this one rather than wait. */
        if (send(SOCK_FD, &f, sizeof(f), MSG_NOSIGNAL | MSG_DONTWAIT) < 0 &&
            errno != EAGAIN && errno != EWOULDBLOCK)
            r->gone = true;
    }
}

int main(int argc, char **argv)
{
    signal(SIGPIPE, SIG_IGN);
    if (argc == 2 && !strcmp(argv[1], "--probe"))
        return probe();
    if (argc != 1) {
        fprintf(stderr, "usage: frame-display-camgrab [--probe]  (Frame Display starts it)\n");
        return 2;
    }
    struct stat sb;
    if (fstat(SOCK_FD, &sb) < 0 || !S_ISSOCK(sb.st_mode)) {
        fprintf(stderr, "frame-display-camgrab: Frame Display starts this; fd 3 isn't its socket\n");
        return 2;
    }
    if (geteuid() == 0 || getuid() == 0)
        return fail("don't run this as root");
    if ((effective_caps() & NEEDED) != NEEDED)
        return fail("the camera helper has no permission yet: run packaging/frame/camera-permission.sh once");

    static xr_state_t st;
    char why[512] = "";
    if (!xr_discover(&st, "XRService", why, sizeof(why)))
        return fail("%s", why);
    if (process_uid(st.pid) != (long)getuid())
        return fail("XRService (pid %d) isn't running as this user", st.pid);

    const xr_camera_t *pair[2];
    if (colour_pair(&st, pair) != 2)
        return fail("SteamVR isn't running the colour cameras: they run while the headset is worn "
                    "and Room View is in colour");

    struct cg_hello hello;
    memset(&hello, 0, sizeof(hello));
    memcpy(hello.magic, "FDCAM001", 8);
    hello.version = 1;
    hello.ncams = 2;
    int fds[2 * MAX_BUFS];
    int nfds = 0;

    const int pidfd = (int)syscall(SYS_pidfd_open, st.pid, 0u);
    if (pidfd < 0)
        return fail("pidfd_open(XRService): %s", strerror(errno));

    struct run r;
    memset(&r, 0, sizeof(r));
    for (int eye = 0; eye < 2; ++eye) {
        const xr_camera_t *c = pair[eye];
        describe(c, &hello.cam[eye]);
        if (c->nqbuf <= 0 || c->nqbuf > MAX_BUFS)
            return fail("%s: XRService's buffers aren't known (VIDIOC_QUERYBUF)", c->path);
        const uint64_t need = (uint64_t)hello.cam[eye].pitch * (hello.cam[eye].height * 3 / 2);
        if (hello.cam[eye].valid_width > hello.cam[eye].pitch || c->planesize[0] < need)
            return fail("%s: not the picture layout this knows (%ux%u, pitch %u, %zu bytes)", c->path,
                        c->width, c->height, hello.cam[eye].pitch, c->planesize[0]);
        for (int i = 0; i < c->nqbuf; ++i) {
            const int fd = (int)syscall(SYS_pidfd_getfd, pidfd, c->qbuf_xfd[i], 0u);
            if (fd < 0)
                return fail("borrowing a camera buffer (pidfd_getfd): %s", strerror(errno));
            fds[nfds++] = fd;
        }
        r.minor[eye] = c->minor;
        r.nbuf[eye] = (unsigned)c->nqbuf;
    }

    if (!tp_event_load(&r.dqbuf, "v4l2", "v4l2_dqbuf", why, sizeof(why)))
        return fail("tracepoint v4l2:v4l2_dqbuf: %s", why);
    r.f_minor = tp_field(&r.dqbuf, "minor");
    r.f_index = tp_field(&r.dqbuf, "index");
    r.f_seq = tp_field(&r.dqbuf, "sequence");
    if (r.f_minor < 0 || r.f_index < 0 || r.f_seq < 0)
        return fail("the v4l2_dqbuf tracepoint lacks the minor, index or sequence field");
    static tp_t tp;
    tp_event_t *events[1] = {&r.dqbuf};
    if (!tp_open(&tp, events, 1, why, sizeof(why)))
        return fail("%s", why);

    /* Everything privileged is done. */
    if (!drop_caps())
        return fail("couldn't give up the camera permissions; stopping");

    char ctrl[CMSG_SPACE(sizeof(fds))];
    memset(ctrl, 0, sizeof(ctrl));
    struct iovec iov = {&hello, sizeof(hello)};
    struct msghdr m = {0};
    m.msg_iov = &iov;
    m.msg_iovlen = 1;
    m.msg_control = ctrl;
    m.msg_controllen = CMSG_SPACE(sizeof(int) * (size_t)nfds);
    struct cmsghdr *cm = CMSG_FIRSTHDR(&m);
    cm->cmsg_level = SOL_SOCKET;
    cm->cmsg_type = SCM_RIGHTS;
    cm->cmsg_len = CMSG_LEN(sizeof(int) * (size_t)nfds);
    memcpy(CMSG_DATA(cm), fds, sizeof(int) * (size_t)nfds);
    if (sendmsg(SOCK_FD, &m, MSG_NOSIGNAL) < 0) {
        fprintf(stderr, "frame-display-camgrab: sending the buffers: %s\n", strerror(errno));
        return 1;
    }
    for (int i = 0; i < nfds; ++i)
        close(fds[i]);

    for (;;) {
        if (tp_poll(&tp, 250, on_sample, &r) < 0) {
            fprintf(stderr, "frame-display-camgrab: the tracepoint stopped\n");
            return 1;
        }
        struct pollfd p[2] = {{pidfd, POLLIN, 0}, {SOCK_FD, 0, 0}};
        poll(p, 2, 0);
        if (p[0].revents) {
            fprintf(stderr, "frame-display-camgrab: XRService has gone\n");
            return 3;
        }
        if (r.gone || (p[1].revents & (POLLHUP | POLLERR)))
            return 0; /* Frame Display closed the socket */
    }
}
