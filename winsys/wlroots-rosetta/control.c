#include "rosetta_wlr.h"

#include <errno.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

#define MAX_CONTROL_PACKET (256u * 1024u)
#define MAX_DEFERRED_HOST_MSGS 32u

struct deferred_msg {
    Rosetta__Display__HostMessage *msg;
};

struct rosetta_control {
    int fd;
    struct wl_event_loop *loop;
    struct wl_event_source *fd_source;
    struct wl_event_source *deferred_idle;
    struct rosetta_control_callbacks cbs;
    void *cb_data;
    uint8_t *rx_buf;
    uint8_t *tx_buf;
    size_t tx_cap;
    struct deferred_msg deferred[MAX_DEFERRED_HOST_MSGS];
    size_t deferred_len;
};

const char *rosetta_sock_dir(void) {
    const char *env = getenv("ROSETTA_DISPLAY_SOCK_DIR");
    return (env && env[0] != '\0') ? env : ROSETTA_DEFAULT_SOCK_DIR;
}

static bool send_guest_message(struct rosetta_control *ctrl,
                               const Rosetta__Display__GuestMessage *msg) {
    if (!ctrl || ctrl->fd < 0) {
        return false;
    }
    const size_t packed = rosetta__display__guest_message__get_packed_size(msg);
    if (packed == 0 || packed > MAX_CONTROL_PACKET) {
        return false;
    }
    if (packed > ctrl->tx_cap) {
        uint8_t *grown = realloc(ctrl->tx_buf, packed);
        if (!grown) {
            return false;
        }
        ctrl->tx_buf = grown;
        ctrl->tx_cap = packed;
    }
    rosetta__display__guest_message__pack(msg, ctrl->tx_buf);
    ssize_t n;
    do {
        n = send(ctrl->fd, ctrl->tx_buf, packed, MSG_NOSIGNAL);
    } while (n < 0 && errno == EINTR);
    if (n < 0) {
        fprintf(stderr, "wlroots-rosetta: control send failed: %s\n", strerror(errno));
        return false;
    }
    return (size_t)n == packed;
}

static Rosetta__Display__HostMessage *recv_host_message(struct rosetta_control *ctrl,
                                                        int *out_fd, bool blocking) {
    if (out_fd) {
        *out_fd = -1;
    }
    struct iovec iov = {
        .iov_base = ctrl->rx_buf,
        .iov_len = MAX_CONTROL_PACKET,
    };
    union {
        struct cmsghdr align;
        uint8_t buf[CMSG_SPACE(sizeof(int))];
    } cmsg_buf;
    memset(&cmsg_buf, 0, sizeof(cmsg_buf));

    struct msghdr hdr = {0};
    hdr.msg_iov = &iov;
    hdr.msg_iovlen = 1;
    hdr.msg_control = cmsg_buf.buf;
    hdr.msg_controllen = sizeof(cmsg_buf.buf);

    const int flags = MSG_CMSG_CLOEXEC | (blocking ? 0 : MSG_DONTWAIT);
    ssize_t n;
    do {
        n = recvmsg(ctrl->fd, &hdr, flags);
    } while (n < 0 && errno == EINTR);

    if (n <= 0) {
        return NULL;
    }

    int received_fd = -1;
    for (struct cmsghdr *c = CMSG_FIRSTHDR(&hdr); c != NULL; c = CMSG_NXTHDR(&hdr, c)) {
        if (c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_RIGHTS &&
            c->cmsg_len >= CMSG_LEN(sizeof(int))) {
            memcpy(&received_fd, CMSG_DATA(c), sizeof(int));
            break;
        }
    }

    Rosetta__Display__HostMessage *msg =
        rosetta__display__host_message__unpack(NULL, (size_t)n, ctrl->rx_buf);
    if (!msg) {
        if (received_fd >= 0) {
            close(received_fd);
        }
        return NULL;
    }

    if (out_fd) {
        *out_fd = received_fd;
    } else if (received_fd >= 0) {
        close(received_fd);
    }
    return msg;
}

static void dispatch_host_message(struct rosetta_control *ctrl,
                                  const Rosetta__Display__HostMessage *msg) {
    switch (msg->payload_case) {
    case ROSETTA__DISPLAY__HOST_MESSAGE__PAYLOAD_FRAME_DONE:
        if (ctrl->cbs.on_frame_done && msg->frame_done) {
            ctrl->cbs.on_frame_done(ctrl->cb_data, msg->frame_done->frame_seq,
                                    msg->frame_done->vsync_time_ns);
        }
        break;
    case ROSETTA__DISPLAY__HOST_MESSAGE__PAYLOAD_CONFIGURE:
        if (ctrl->cbs.on_configure && msg->configure) {
            ctrl->cbs.on_configure(ctrl->cb_data, msg->configure->width, msg->configure->height,
                                   msg->configure->refresh_mhz, msg->configure->scale);
        }
        break;
    case ROSETTA__DISPLAY__HOST_MESSAGE__PAYLOAD_VISIBILITY:
        if (ctrl->cbs.on_visibility && msg->visibility) {
            ctrl->cbs.on_visibility(ctrl->cb_data, msg->visibility->visible);
        }
        break;
    case ROSETTA__DISPLAY__HOST_MESSAGE__PAYLOAD_CLIPBOARD_SET:
        if (ctrl->cbs.on_clipboard && msg->clipboard_set) {
            ctrl->cbs.on_clipboard(ctrl->cb_data, msg->clipboard_set->mime_type,
                                   msg->clipboard_set->data.data, msg->clipboard_set->data.len);
        }
        break;
    case ROSETTA__DISPLAY__HOST_MESSAGE__PAYLOAD_IME_COMMIT:
        if (ctrl->cbs.on_ime_commit && msg->ime_commit) {
            ctrl->cbs.on_ime_commit(ctrl->cb_data, msg->ime_commit);
        }
        break;
    default:
        break;
    }
}

static void flush_deferred_idle(void *data) {
    struct rosetta_control *ctrl = data;
    ctrl->deferred_idle = NULL;
    size_t count = ctrl->deferred_len;
    struct deferred_msg batch[MAX_DEFERRED_HOST_MSGS];
    memcpy(batch, ctrl->deferred, count * sizeof(batch[0]));
    ctrl->deferred_len = 0;
    for (size_t i = 0; i < count; i++) {
        dispatch_host_message(ctrl, batch[i].msg);
        rosetta__display__host_message__free_unpacked(batch[i].msg, NULL);
    }
}

static void queue_deferred_msg(struct rosetta_control *ctrl, Rosetta__Display__HostMessage *msg) {
    if (ctrl->deferred_len >= MAX_DEFERRED_HOST_MSGS) {
        fprintf(stderr, "wlroots-rosetta: deferred control queue full, dropping event\n");
        rosetta__display__host_message__free_unpacked(msg, NULL);
        return;
    }
    ctrl->deferred[ctrl->deferred_len++].msg = msg;
    if (!ctrl->deferred_idle && ctrl->loop) {
        ctrl->deferred_idle = wl_event_loop_add_idle(ctrl->loop, flush_deferred_idle, ctrl);
    }
}

static int on_control_readable(int fd, uint32_t mask, void *data) {
    struct rosetta_control *ctrl = data;
    if (mask & (WL_EVENT_HANGUP | WL_EVENT_ERROR)) {
        fprintf(stderr, "wlroots-rosetta: host control socket closed\n");
        if (ctrl->fd_source) {
            wl_event_source_remove(ctrl->fd_source);
            ctrl->fd_source = NULL;
        }
        close(ctrl->fd);
        ctrl->fd = -1;
        return 0;
    }

    for (;;) {
        Rosetta__Display__HostMessage *msg = recv_host_message(ctrl, NULL, false);
        if (!msg) {
            break;
        }
        dispatch_host_message(ctrl, msg);
        rosetta__display__host_message__free_unpacked(msg, NULL);
    }
    return 0;
}

static int connect_seqpacket(const char *path) {
    int fd = socket(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC, 0);
    if (fd < 0) {
        return -1;
    }
    struct sockaddr_un addr = {0};
    addr.sun_family = AF_UNIX;
    if (strlen(path) >= sizeof(addr.sun_path)) {
        close(fd);
        errno = ENAMETOOLONG;
        return -1;
    }
    strcpy(addr.sun_path, path);
    if (connect(fd, (struct sockaddr *)&addr, sizeof(addr)) < 0) {
        int saved = errno;
        close(fd);
        errno = saved;
        return -1;
    }
    return fd;
}

struct rosetta_control *rosetta_control_connect(struct wl_event_loop *loop,
                                                struct rosetta_host_info *out_info) {
    char path[sizeof(((struct sockaddr_un *)0)->sun_path)];
    int n = snprintf(path, sizeof(path), "%s/control", rosetta_sock_dir());
    if (n <= 0 || (size_t)n >= sizeof(path)) {
        fprintf(stderr, "wlroots-rosetta: control socket path too long\n");
        return NULL;
    }

    int fd = connect_seqpacket(path);
    if (fd < 0) {
        fprintf(stderr, "wlroots-rosetta: connect(%s) failed: %s\n", path, strerror(errno));
        return NULL;
    }

    struct rosetta_control *ctrl = calloc(1, sizeof(*ctrl));
    if (!ctrl) {
        close(fd);
        return NULL;
    }
    ctrl->fd = fd;
    ctrl->loop = loop;
    ctrl->rx_buf = malloc(MAX_CONTROL_PACKET);
    ctrl->tx_cap = 16384;
    ctrl->tx_buf = malloc(ctrl->tx_cap);
    if (!ctrl->rx_buf || !ctrl->tx_buf) {
        rosetta_control_destroy(ctrl);
        return NULL;
    }

    Rosetta__Display__ClientHello hello = ROSETTA__DISPLAY__CLIENT_HELLO__INIT;
    hello.protocol_version = ROSETTA_PROTOCOL_VERSION;
    Rosetta__Display__GuestMessage req = ROSETTA__DISPLAY__GUEST_MESSAGE__INIT;
    req.payload_case = ROSETTA__DISPLAY__GUEST_MESSAGE__PAYLOAD_HELLO;
    req.hello = &hello;
    if (!send_guest_message(ctrl, &req)) {
        rosetta_control_destroy(ctrl);
        return NULL;
    }

    bool got_hello = false;
    while (!got_hello) {
        Rosetta__Display__HostMessage *reply = recv_host_message(ctrl, NULL, true);
        if (!reply) {
            fprintf(stderr, "wlroots-rosetta: EOF waiting for HostHello\n");
            rosetta_control_destroy(ctrl);
            return NULL;
        }
        if (reply->payload_case == ROSETTA__DISPLAY__HOST_MESSAGE__PAYLOAD_HELLO && reply->hello) {
            out_info->width = reply->hello->width ? reply->hello->width : 1280;
            out_info->height = reply->hello->height ? reply->hello->height : 720;
            out_info->refresh_mhz = reply->hello->refresh_mhz ? reply->hello->refresh_mhz : 60000;
            out_info->scale = reply->hello->scale > 0.0f ? reply->hello->scale : 1.0f;
            out_info->bgra_supported = reply->hello->bgra_supported;
            got_hello = true;
            rosetta__display__host_message__free_unpacked(reply, NULL);
        } else {
            queue_deferred_msg(ctrl, reply);
        }
    }

    ctrl->fd_source = wl_event_loop_add_fd(loop, ctrl->fd, WL_EVENT_READABLE,
                                           on_control_readable, ctrl);
    if (!ctrl->fd_source) {
        rosetta_control_destroy(ctrl);
        return NULL;
    }
    return ctrl;
}

void rosetta_control_set_callbacks(struct rosetta_control *ctrl,
                                   const struct rosetta_control_callbacks *cbs, void *data) {
    ctrl->cbs = *cbs;
    ctrl->cb_data = data;
    if (ctrl->deferred_len > 0 && !ctrl->deferred_idle && ctrl->loop) {
        ctrl->deferred_idle = wl_event_loop_add_idle(ctrl->loop, flush_deferred_idle, ctrl);
    }
}

void rosetta_control_destroy(struct rosetta_control *ctrl) {
    if (!ctrl) {
        return;
    }
    if (ctrl->deferred_idle) {
        wl_event_source_remove(ctrl->deferred_idle);
    }
    for (size_t i = 0; i < ctrl->deferred_len; i++) {
        rosetta__display__host_message__free_unpacked(ctrl->deferred[i].msg, NULL);
    }
    if (ctrl->fd_source) {
        wl_event_source_remove(ctrl->fd_source);
    }
    if (ctrl->fd >= 0) {
        close(ctrl->fd);
    }
    free(ctrl->rx_buf);
    free(ctrl->tx_buf);
    free(ctrl);
}

bool rosetta_control_shm_create(struct rosetta_control *ctrl, uint32_t buffer_id, uint32_t width,
                                uint32_t height, uint32_t drm_fourcc, uint32_t stride,
                                uint64_t size, uint32_t *out_cb_handle, int *out_fd,
                                uint64_t *out_size) {
    Rosetta__Display__ShmBufferCreate create = ROSETTA__DISPLAY__SHM_BUFFER_CREATE__INIT;
    create.buffer_id = buffer_id;
    create.width = width;
    create.height = height;
    create.drm_fourcc = drm_fourcc;
    create.stride = stride;
    create.size = size;

    Rosetta__Display__GuestMessage req = ROSETTA__DISPLAY__GUEST_MESSAGE__INIT;
    req.payload_case = ROSETTA__DISPLAY__GUEST_MESSAGE__PAYLOAD_SHM_CREATE;
    req.shm_create = &create;
    if (!send_guest_message(ctrl, &req)) {
        return false;
    }

    for (;;) {
        int fd = -1;
        Rosetta__Display__HostMessage *reply = recv_host_message(ctrl, &fd, true);
        if (!reply) {
            if (fd >= 0) {
                close(fd);
            }
            return false;
        }
        if (reply->payload_case == ROSETTA__DISPLAY__HOST_MESSAGE__PAYLOAD_SHM_CREATED &&
            reply->shm_created && reply->shm_created->buffer_id == buffer_id) {
            bool ok = reply->shm_created->ok && fd >= 0 && reply->shm_created->cb_handle != 0;
            if (ok) {
                *out_cb_handle = reply->shm_created->cb_handle;
                *out_fd = fd;
                *out_size = reply->shm_created->size;
            } else if (fd >= 0) {
                close(fd);
            }
            rosetta__display__host_message__free_unpacked(reply, NULL);
            return ok;
        }
        if (fd >= 0) {
            close(fd);
        }
        queue_deferred_msg(ctrl, reply);
    }
}

bool rosetta_control_shm_update(struct rosetta_control *ctrl, uint32_t buffer_id, int32_t x,
                                int32_t y, int32_t width, int32_t height, uint32_t offset,
                                uint32_t stride, uint32_t drm_fourcc) {
    Rosetta__Display__ShmBufferUpdate upd = ROSETTA__DISPLAY__SHM_BUFFER_UPDATE__INIT;
    upd.buffer_id = buffer_id;
    upd.x = x;
    upd.y = y;
    upd.width = width;
    upd.height = height;
    upd.offset = offset;
    upd.stride = stride;
    upd.drm_fourcc = drm_fourcc;

    Rosetta__Display__GuestMessage req = ROSETTA__DISPLAY__GUEST_MESSAGE__INIT;
    req.payload_case = ROSETTA__DISPLAY__GUEST_MESSAGE__PAYLOAD_SHM_UPDATE;
    req.shm_update = &upd;
    return send_guest_message(ctrl, &req);
}

void rosetta_control_shm_destroy(struct rosetta_control *ctrl, uint32_t buffer_id) {
    Rosetta__Display__ShmBufferDestroy del = ROSETTA__DISPLAY__SHM_BUFFER_DESTROY__INIT;
    del.buffer_id = buffer_id;

    Rosetta__Display__GuestMessage req = ROSETTA__DISPLAY__GUEST_MESSAGE__INIT;
    req.payload_case = ROSETTA__DISPLAY__GUEST_MESSAGE__PAYLOAD_SHM_DESTROY;
    req.shm_destroy = &del;
    (void)send_guest_message(ctrl, &req);
}

bool rosetta_control_present_scene(struct rosetta_control *ctrl, uint64_t frame_seq,
                                   const struct rosetta_layer *layers, size_t layers_len) {
    if (layers_len > ROSETTA_MAX_COMPOSE_LAYERS) {
        layers_len = ROSETTA_MAX_COMPOSE_LAYERS;
    }

    Rosetta__Display__ComposeLayer pb_layers[ROSETTA_MAX_COMPOSE_LAYERS];
    Rosetta__Display__ComposeLayer *pb_ptrs[ROSETTA_MAX_COMPOSE_LAYERS];
    for (size_t i = 0; i < layers_len; i++) {
        rosetta__display__compose_layer__init(&pb_layers[i]);
        pb_layers[i].cb_handle = layers[i].cb_handle;
        pb_layers[i].compose_mode = layers[i].compose_mode;
        pb_layers[i].dst_left = layers[i].dst_left;
        pb_layers[i].dst_top = layers[i].dst_top;
        pb_layers[i].dst_right = layers[i].dst_right;
        pb_layers[i].dst_bottom = layers[i].dst_bottom;
        pb_layers[i].src_left = layers[i].src_left;
        pb_layers[i].src_top = layers[i].src_top;
        pb_layers[i].src_right = layers[i].src_right;
        pb_layers[i].src_bottom = layers[i].src_bottom;
        pb_layers[i].blend_mode = layers[i].blend_mode;
        pb_layers[i].alpha = layers[i].alpha;
        pb_layers[i].color_rgba = layers[i].color_rgba;
        pb_layers[i].transform = layers[i].transform;
        pb_layers[i].direct_scanout = layers[i].direct_scanout;
        pb_ptrs[i] = &pb_layers[i];
    }

    Rosetta__Display__PresentScene present = ROSETTA__DISPLAY__PRESENT_SCENE__INIT;
    present.frame_seq = frame_seq;
    present.n_layers = layers_len;
    present.layers = pb_ptrs;

    Rosetta__Display__GuestMessage req = ROSETTA__DISPLAY__GUEST_MESSAGE__INIT;
    req.payload_case = ROSETTA__DISPLAY__GUEST_MESSAGE__PAYLOAD_PRESENT;
    req.present = &present;
    return send_guest_message(ctrl, &req);
}

bool rosetta_control_send_clipboard(struct rosetta_control *ctrl, const char *mime_type,
                                    const uint8_t *bytes, size_t len) {
    Rosetta__Display__ClipboardSet clip = ROSETTA__DISPLAY__CLIPBOARD_SET__INIT;
    clip.mime_type = (char *)(mime_type ? mime_type : "text/plain;charset=utf-8");
    clip.data.data = (uint8_t *)bytes;
    clip.data.len = len;

    Rosetta__Display__GuestMessage req = ROSETTA__DISPLAY__GUEST_MESSAGE__INIT;
    req.payload_case = ROSETTA__DISPLAY__GUEST_MESSAGE__PAYLOAD_CLIPBOARD_SET;
    req.clipboard_set = &clip;
    return send_guest_message(ctrl, &req);
}

bool rosetta_control_send_pointer_lock(struct rosetta_control *ctrl, bool locked) {
    Rosetta__Display__PointerLockRequest lock = ROSETTA__DISPLAY__POINTER_LOCK_REQUEST__INIT;
    lock.locked = locked;

    Rosetta__Display__GuestMessage req = ROSETTA__DISPLAY__GUEST_MESSAGE__INIT;
    req.payload_case = ROSETTA__DISPLAY__GUEST_MESSAGE__PAYLOAD_POINTER_LOCK;
    req.pointer_lock = &lock;
    return send_guest_message(ctrl, &req);
}

bool rosetta_control_send_ime_state(struct rosetta_control *ctrl, bool active, int32_t cursor_x,
                                    int32_t cursor_y, int32_t cursor_w, int32_t cursor_h) {
    Rosetta__Display__ImeState ime = ROSETTA__DISPLAY__IME_STATE__INIT;
    ime.active = active;
    ime.cursor_x = cursor_x;
    ime.cursor_y = cursor_y;
    ime.cursor_width = cursor_w;
    ime.cursor_height = cursor_h;

    Rosetta__Display__GuestMessage req = ROSETTA__DISPLAY__GUEST_MESSAGE__INIT;
    req.payload_case = ROSETTA__DISPLAY__GUEST_MESSAGE__PAYLOAD_IME_STATE;
    req.ime_state = &ime;
    return send_guest_message(ctrl, &req);
}
