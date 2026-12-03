#include <errno.h>
#include <fcntl.h>
#include <linux/input.h>
#include <poll.h>
#include <signal.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <sys/wait.h>
#include <unistd.h>
#include <wayland-client.h>

#include "rosetta-gfxstream-client.h"
#include "rosetta/display/display.pb-c.h"
#include "xdg-shell-client.h"

struct mock_shm {
    uint32_t id;
    uint32_t cb_handle;
    int fd;
    size_t size;
    int updates;
    bool saw_partial_update;
};

struct mock_host {
    struct mock_shm shms[128];
    int shm_count;
    int presents;
    bool saw_2d;
    bool saw_3d_slot0;
    bool saw_3d_slot1;
    uint32_t max_dst_right;
    bool sent_configure;
    bool sent_input;
};

static void send_host_msg(int fd, const Rosetta__Display__HostMessage *msg, int pass_fd) {
    size_t sz = rosetta__display__host_message__get_packed_size(msg);
    uint8_t buf[4096];
    rosetta__display__host_message__pack(msg, buf);
    struct iovec iov = { .iov_base = buf, .iov_len = sz };
    struct msghdr hdr = {0};
    hdr.msg_iov = &iov;
    hdr.msg_iovlen = 1;
    union {
        struct cmsghdr align;
        uint8_t c[CMSG_SPACE(sizeof(int))];
    } cmsg;
    if (pass_fd >= 0) {
        memset(&cmsg, 0, sizeof(cmsg));
        hdr.msg_control = cmsg.c;
        hdr.msg_controllen = sizeof(cmsg.c);
        struct cmsghdr *ch = CMSG_FIRSTHDR(&hdr);
        ch->cmsg_level = SOL_SOCKET;
        ch->cmsg_type = SCM_RIGHTS;
        ch->cmsg_len = CMSG_LEN(sizeof(int));
        memcpy(CMSG_DATA(ch), &pass_fd, sizeof(int));
    }
    if (sendmsg(fd, &hdr, MSG_NOSIGNAL) < 0) {
        perror("sendmsg");
    }
}

static int bind_seqpacket(const char *path) {
    unlink(path);
    int fd = socket(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
    if (fd < 0) {
        perror("socket");
        exit(1);
    }
    struct sockaddr_un addr = {0};
    addr.sun_family = AF_UNIX;
    strncpy(addr.sun_path, path, sizeof(addr.sun_path) - 1);
    if (bind(fd, (struct sockaddr *)&addr, sizeof(addr)) < 0 || listen(fd, 4) < 0) {
        perror("bind/listen");
        exit(1);
    }
    return fd;
}

struct client_state {
    struct wl_compositor *compositor;
    struct wl_shm *shm;
    struct xdg_wm_base *wm_base;
    struct zwp_rosetta_gfxstream_v1 *gfx;
    bool configured_2d;
    bool configured_3d;
    bool released_3d;
};

static void wm_ping(void *d, struct xdg_wm_base *wm, uint32_t serial) {
    (void)d;
    xdg_wm_base_pong(wm, serial);
}
static const struct xdg_wm_base_listener wm_listener = { .ping = wm_ping };

static void cfg_2d(void *d, struct xdg_surface *s, uint32_t serial) {
    xdg_surface_ack_configure(s, serial);
    ((struct client_state *)d)->configured_2d = true;
}
static const struct xdg_surface_listener surf_2d_listener = { .configure = cfg_2d };

static void cfg_3d(void *d, struct xdg_surface *s, uint32_t serial) {
    xdg_surface_ack_configure(s, serial);
    ((struct client_state *)d)->configured_3d = true;
}
static const struct xdg_surface_listener surf_3d_listener = { .configure = cfg_3d };

static void on_buf_release(void *d, struct wl_buffer *b) {
    (void)b;
    ((struct client_state *)d)->released_3d = true;
}
static const struct wl_buffer_listener buf_listener = { .release = on_buf_release };

static void on_global(void *d, struct wl_registry *r, uint32_t name, const char *iface,
                      uint32_t ver) {
    (void)ver;
    struct client_state *st = d;
    if (strcmp(iface, wl_compositor_interface.name) == 0) {
        st->compositor = wl_registry_bind(r, name, &wl_compositor_interface, 4);
    } else if (strcmp(iface, wl_shm_interface.name) == 0) {
        st->shm = wl_registry_bind(r, name, &wl_shm_interface, 1);
    } else if (strcmp(iface, xdg_wm_base_interface.name) == 0) {
        st->wm_base = wl_registry_bind(r, name, &xdg_wm_base_interface, 1);
        xdg_wm_base_add_listener(st->wm_base, &wm_listener, st);
    } else if (strcmp(iface, zwp_rosetta_gfxstream_v1_interface.name) == 0) {
        st->gfx = wl_registry_bind(r, name, &zwp_rosetta_gfxstream_v1_interface, 1);
    }
}
static void on_global_remove(void *d, struct wl_registry *r, uint32_t name) {
    (void)d;
    (void)r;
    (void)name;
}
static const struct wl_registry_listener reg_listener = {
    .global = on_global,
    .global_remove = on_global_remove,
};

static int run_client(const char *xdg_dir) {
    setenv("XDG_RUNTIME_DIR", xdg_dir, 1);
    struct wl_display *dpy = NULL;
    for (int i = 0; i < 100 && !dpy; i++) {
        dpy = wl_display_connect("wayland-0");
        if (!dpy) {
            usleep(50000);
        }
    }
    if (!dpy) {
        fprintf(stderr, "client: could not connect to wayland-0\n");
        return 2;
    }

    struct client_state st = {0};
    struct wl_registry *reg = wl_display_get_registry(dpy);
    wl_registry_add_listener(reg, &reg_listener, &st);
    wl_display_roundtrip(dpy);
    if (!st.compositor || !st.shm || !st.wm_base || !st.gfx) {
        fprintf(stderr, "client: missing required globals\n");
        return 3;
    }

    struct wl_surface *w2d = wl_compositor_create_surface(st.compositor);
    struct xdg_surface *x2d = xdg_wm_base_get_xdg_surface(st.wm_base, w2d);
    xdg_surface_add_listener(x2d, &surf_2d_listener, &st);
    xdg_surface_get_toplevel(x2d);
    wl_surface_commit(w2d);

    struct wl_surface *w3d = wl_compositor_create_surface(st.compositor);
    struct xdg_surface *x3d = xdg_wm_base_get_xdg_surface(st.wm_base, w3d);
    xdg_surface_add_listener(x3d, &surf_3d_listener, &st);
    xdg_surface_get_toplevel(x3d);
    wl_surface_commit(w3d);

    while (!st.configured_2d || !st.configured_3d) {
        if (wl_display_dispatch(dpy) < 0) {
            return 4;
        }
    }

    int shm_fd = memfd_create("client-2d", MFD_CLOEXEC);
    const size_t sz = 320u * 240u * 4u;
    if (ftruncate(shm_fd, (off_t)sz) < 0) {
        return 5;
    }
    uint32_t *px = mmap(NULL, sz, PROT_READ | PROT_WRITE, MAP_SHARED, shm_fd, 0);
    for (size_t i = 0; i < 320u * 240u; i++) {
        px[i] = 0xFF11AA22u;
    }
    struct wl_shm_pool *pool = wl_shm_create_pool(st.shm, shm_fd, (int)sz);
    struct wl_buffer *b2d =
        wl_shm_pool_create_buffer(pool, 0, 320, 240, 320 * 4, WL_SHM_FORMAT_ARGB8888);
    wl_surface_attach(w2d, b2d, 0, 0);
    wl_surface_damage_buffer(w2d, 0, 0, 320, 240);
    wl_surface_commit(w2d);

    struct wl_buffer *b3d_0 =
        zwp_rosetta_gfxstream_v1_create_buffer(st.gfx, 0x40000001u, 400, 300, 0x34324241u);
    wl_buffer_add_listener(b3d_0, &buf_listener, &st);
    wl_surface_attach(w3d, b3d_0, 0, 0);
    wl_surface_damage_buffer(w3d, 0, 0, 400, 300);
    wl_surface_commit(w3d);
    wl_display_roundtrip(dpy);

    usleep(120000);
    wl_surface_attach(w2d, b2d, 0, 0);
    wl_surface_damage_buffer(w2d, 5, 5, 10, 10);
    wl_surface_commit(w2d);
    wl_display_roundtrip(dpy);

    usleep(120000);
    struct wl_buffer *b3d_1 =
        zwp_rosetta_gfxstream_v1_create_buffer(st.gfx, 0x40000002u, 400, 300, 0x34324241u);
    wl_surface_attach(w3d, b3d_1, 0, 0);
    wl_surface_damage_buffer(w3d, 0, 0, 400, 300);
    wl_surface_commit(w3d);
    wl_display_flush(dpy);

    for (int i = 0; i < 40 && !st.released_3d; i++) {
        wl_display_dispatch_pending(dpy);
        struct pollfd p = { .fd = wl_display_get_fd(dpy), .events = POLLIN };
        if (poll(&p, 1, 50) > 0) {
            wl_display_dispatch(dpy);
        }
    }
    usleep(120000);
    wl_display_disconnect(dpy);
    return st.released_3d ? 0 : 6;
}

static void handle_guest_packet(struct mock_host *h, int ctrl_fd, int in_fd, const uint8_t *buf,
                                size_t len) {
    Rosetta__Display__GuestMessage *gm = rosetta__display__guest_message__unpack(NULL, len, buf);
    if (!gm) {
        return;
    }
    if (gm->payload_case == ROSETTA__DISPLAY__GUEST_MESSAGE__PAYLOAD_HELLO) {
        Rosetta__Display__HostHello hh = ROSETTA__DISPLAY__HOST_HELLO__INIT;
        hh.protocol_version = 1;
        hh.width = 1280;
        hh.height = 720;
        hh.refresh_mhz = 60000;
        hh.scale = 1.0f;
        hh.bgra_supported = true;
        Rosetta__Display__HostMessage hm = ROSETTA__DISPLAY__HOST_MESSAGE__INIT;
        hm.payload_case = ROSETTA__DISPLAY__HOST_MESSAGE__PAYLOAD_HELLO;
        hm.hello = &hh;
        send_host_msg(ctrl_fd, &hm, -1);

        Rosetta__Display__VisibilityChanged vis = ROSETTA__DISPLAY__VISIBILITY_CHANGED__INIT;
        vis.visible = true;
        hm.payload_case = ROSETTA__DISPLAY__HOST_MESSAGE__PAYLOAD_VISIBILITY;
        hm.visibility = &vis;
        send_host_msg(ctrl_fd, &hm, -1);
    } else if (gm->payload_case == ROSETTA__DISPLAY__GUEST_MESSAGE__PAYLOAD_SHM_CREATE &&
               h->shm_count < 128) {
        struct mock_shm *e = &h->shms[h->shm_count++];
        e->id = gm->shm_create->buffer_id;
        e->cb_handle = 100u + e->id;
        e->size = (size_t)gm->shm_create->size;
        e->fd = memfd_create("host-shm", MFD_CLOEXEC);
        (void)ftruncate(e->fd, (off_t)e->size);
        Rosetta__Display__ShmBufferCreated cr = ROSETTA__DISPLAY__SHM_BUFFER_CREATED__INIT;
        cr.buffer_id = e->id;
        cr.cb_handle = e->cb_handle;
        cr.size = e->size;
        cr.ok = true;
        Rosetta__Display__HostMessage hm = ROSETTA__DISPLAY__HOST_MESSAGE__INIT;
        hm.payload_case = ROSETTA__DISPLAY__HOST_MESSAGE__PAYLOAD_SHM_CREATED;
        hm.shm_created = &cr;
        send_host_msg(ctrl_fd, &hm, e->fd);
    } else if (gm->payload_case == ROSETTA__DISPLAY__GUEST_MESSAGE__PAYLOAD_SHM_UPDATE) {
        for (int i = 0; i < h->shm_count; i++) {
            if (h->shms[i].id == gm->shm_update->buffer_id) {
                h->shms[i].updates++;
                if (gm->shm_update->x == 5 && gm->shm_update->y == 5 &&
                    gm->shm_update->width == 10 && gm->shm_update->height == 10) {
                    h->shms[i].saw_partial_update = true;
                }
            }
        }
    } else if (gm->payload_case == ROSETTA__DISPLAY__GUEST_MESSAGE__PAYLOAD_PRESENT) {
        h->presents++;
        for (size_t i = 0; i < gm->present->n_layers; i++) {
            Rosetta__Display__ComposeLayer *l = gm->present->layers[i];
            if (l->cb_handle == 0x40000001u) {
                h->saw_3d_slot0 = true;
            }
            if (l->cb_handle == 0x40000002u) {
                h->saw_3d_slot1 = true;
            }
            if (l->cb_handle >= 100u && l->cb_handle < 1000u) {
                h->saw_2d = true;
            }
            if (l->dst_right > 0 && (uint32_t)l->dst_right > h->max_dst_right) {
                h->max_dst_right = (uint32_t)l->dst_right;
            }
        }
        Rosetta__Display__FrameDone fdm = ROSETTA__DISPLAY__FRAME_DONE__INIT;
        fdm.frame_seq = gm->present->frame_seq;
        fdm.vsync_time_ns = gm->present->frame_seq * 16666667ULL;
        Rosetta__Display__HostMessage hm = ROSETTA__DISPLAY__HOST_MESSAGE__INIT;
        hm.payload_case = ROSETTA__DISPLAY__HOST_MESSAGE__PAYLOAD_FRAME_DONE;
        hm.frame_done = &fdm;
        send_host_msg(ctrl_fd, &hm, -1);

        if (in_fd >= 0 && !h->sent_input && h->saw_3d_slot0) {
            h->sent_input = true;
            struct input_event evs[4] = {
                { .type = EV_REL, .code = REL_X, .value = 12 },
                { .type = EV_REL, .code = REL_Y, .value = 8 },
                { .type = EV_KEY, .code = KEY_A, .value = 1 },
                { .type = EV_SYN, .code = SYN_REPORT, .value = 0 },
            };
            (void)send(in_fd, evs, sizeof(evs), MSG_NOSIGNAL);
        }
        if (!h->sent_configure && h->saw_3d_slot1 && h->saw_2d) {
            h->sent_configure = true;
            Rosetta__Display__DisplayConfigure cfg = ROSETTA__DISPLAY__DISPLAY_CONFIGURE__INIT;
            cfg.width = 1920;
            cfg.height = 1080;
            cfg.refresh_mhz = 120000;
            cfg.scale = 1.0f;
            hm.payload_case = ROSETTA__DISPLAY__HOST_MESSAGE__PAYLOAD_CONFIGURE;
            hm.configure = &cfg;
            send_host_msg(ctrl_fd, &hm, -1);
        }
    }
    rosetta__display__guest_message__free_unpacked(gm, NULL);
}

int main(int argc, char **argv) {
    if (argc < 3) {
        fprintf(stderr, "usage: %s <libwlroots-rosetta.so> <labwc-bin>\n", argv[0]);
        return 2;
    }
    char tmp_tpl[] = "/tmp/rosetta-wlr-test-XXXXXX";
    char *root = mkdtemp(tmp_tpl);
    if (!root) {
        perror("mkdtemp");
        return 1;
    }
    char sock_dir[256], xdg_dir[256], ctrl_path[300], in_path[300];
    snprintf(sock_dir, sizeof(sock_dir), "%s/sock", root);
    snprintf(xdg_dir, sizeof(xdg_dir), "%s/xdg", root);
    snprintf(ctrl_path, sizeof(ctrl_path), "%s/control", sock_dir);
    snprintf(in_path, sizeof(in_path), "%s/input", sock_dir);
    mkdir(sock_dir, 0755);
    mkdir(xdg_dir, 0700);

    int ctrl_l = bind_seqpacket(ctrl_path);
    int in_l = bind_seqpacket(in_path);

    pid_t labwc_pid = fork();
    if (labwc_pid == 0) {
        setenv("LD_PRELOAD", argv[1], 1);
        setenv("WLR_BACKENDS", "rosetta", 1);
        setenv("WLR_RENDERER", "rosetta", 1);
        setenv("ROSETTA_DISPLAY_SOCK_DIR", sock_dir, 1);
        setenv("XDG_RUNTIME_DIR", xdg_dir, 1);
        execl(argv[2], "labwc", NULL);
        perror("exec labwc");
        _exit(127);
    }

    pid_t client_pid = fork();
    if (client_pid == 0) {
        _exit(run_client(xdg_dir));
    }

    struct mock_host host = {0};
    int ctrl_fd = -1, in_fd = -1;
    uint8_t *rx = malloc(256u * 1024u);
    int client_status = -1;
    bool client_done = false;

    for (int iter = 0; iter < 400; iter++) {
        if (!client_done && waitpid(client_pid, &client_status, WNOHANG) == client_pid) {
            client_done = true;
            if (host.max_dst_right >= 1920) {
                break;
            }
        }
        struct pollfd pfds[3] = {
            { .fd = ctrl_l, .events = POLLIN },
            { .fd = in_l, .events = POLLIN },
            { .fd = ctrl_fd, .events = POLLIN },
        };
        if (poll(pfds, ctrl_fd >= 0 ? 3 : 2, 25) <= 0) {
            continue;
        }
        if (pfds[0].revents & POLLIN) {
            ctrl_fd = accept4(ctrl_l, NULL, NULL, SOCK_CLOEXEC);
        }
        if (pfds[1].revents & POLLIN) {
            in_fd = accept4(in_l, NULL, NULL, SOCK_CLOEXEC);
        }
        if (ctrl_fd >= 0 && (pfds[2].revents & POLLIN)) {
            ssize_t n = recv(ctrl_fd, rx, 256u * 1024u, 0);
            if (n <= 0) {
                break;
            }
            handle_guest_packet(&host, ctrl_fd, in_fd, rx, (size_t)n);
            if (client_done && host.max_dst_right >= 1920) {
                break;
            }
        }
    }

    kill(labwc_pid, SIGTERM);
    int lw_status = 0;
    waitpid(labwc_pid, &lw_status, 0);
    if (!client_done) {
        waitpid(client_pid, &client_status, 0);
    }

    bool saw_partial = false;
    for (int i = 0; i < host.shm_count; i++) {
        if (host.shms[i].saw_partial_update) {
            saw_partial = true;
        }
        close(host.shms[i].fd);
    }
    free(rx);
    if (ctrl_fd >= 0) close(ctrl_fd);
    if (in_fd >= 0) close(in_fd);
    close(ctrl_l);
    close(in_l);

    printf("labwc_smoke: presents=%d shms=%d 2d=%d 3d=(%d,%d) partial=%d max_w=%u client=%d\n",
           host.presents, host.shm_count, host.saw_2d, host.saw_3d_slot0, host.saw_3d_slot1,
           saw_partial, host.max_dst_right,
           WIFEXITED(client_status) ? WEXITSTATUS(client_status) : -1);

    if (!host.saw_2d || !host.saw_3d_slot0 || !host.saw_3d_slot1 || !saw_partial ||
        host.max_dst_right < 1920 || !WIFEXITED(client_status) || WEXITSTATUS(client_status) != 0) {
        return 1;
    }
    return 0;
}
