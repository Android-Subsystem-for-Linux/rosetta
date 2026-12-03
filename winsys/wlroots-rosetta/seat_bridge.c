#include "rosetta_wlr.h"

#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <wlr/types/wlr_compositor.h>
#include <wlr/types/wlr_data_device.h>
#include <wlr/types/wlr_seat.h>
#include <wlr/types/wlr_text_input_v3.h>

#define MAX_CLIPBOARD_BYTES (128u * 1024u)

struct rosetta_data_source {
    struct wlr_data_source base;
    uint8_t *bytes;
    size_t len;
};

struct clipboard_reader {
    struct rosetta_seat_bridge *bridge;
    int fd;
    struct wl_event_source *source;
    char *mime_type;
    uint8_t *buf;
    size_t len;
    size_t cap;
};

struct tracked_text_input {
    struct rosetta_seat_bridge *bridge;
    struct wlr_text_input_v3 *ti;
    struct wl_list link;
    struct wl_listener enable;
    struct wl_listener commit;
    struct wl_listener disable;
    struct wl_listener destroy;
};

struct rosetta_seat_bridge {
    struct wl_display *display;
    struct wl_event_loop *loop;
    struct wlr_seat *seat;
    struct rosetta_control *ctrl;
    struct wlr_text_input_manager_v3 *ti_mgr;
    struct wl_list text_inputs;
    struct wl_listener ti_new;
    struct wl_listener seat_destroy;
    struct wl_listener set_selection;
    struct wl_listener kbd_focus;
    struct clipboard_reader *reader;
    bool ime_active_sent;
};

static struct rosetta_seat_bridge g_bridge = {0};

static void rosetta_source_send(struct wlr_data_source *wlr_source, const char *mime_type,
                                int32_t fd) {
    struct rosetta_data_source *src = wl_container_of(wlr_source, src, base);
    size_t off = 0;
    while (off < src->len) {
        ssize_t n = write(fd, src->bytes + off, src->len - off);
        if (n > 0) {
            off += (size_t)n;
        } else if (n < 0 && errno == EINTR) {
            continue;
        } else {
            break;
        }
    }
    close(fd);
}

static void rosetta_source_destroy(struct wlr_data_source *wlr_source) {
    struct rosetta_data_source *src = wl_container_of(wlr_source, src, base);
    free(src->bytes);
    free(src);
}

static const struct wlr_data_source_impl rosetta_data_source_impl = {
    .send = rosetta_source_send,
    .destroy = rosetta_source_destroy,
};

static void add_mime_type(struct wlr_data_source *source, const char *mime) {
    char **entry = wl_array_add(&source->mime_types, sizeof(char *));
    if (entry) {
        *entry = strdup(mime);
    }
}

static void cancel_clipboard_reader(struct rosetta_seat_bridge *b) {
    struct clipboard_reader *r = b->reader;
    if (!r) {
        return;
    }
    b->reader = NULL;
    if (r->source) {
        wl_event_source_remove(r->source);
    }
    if (r->fd >= 0) {
        close(r->fd);
    }
    free(r->mime_type);
    free(r->buf);
    free(r);
}

static int on_clipboard_pipe_readable(int fd, uint32_t mask, void *data) {
    struct clipboard_reader *r = data;
    struct rosetta_seat_bridge *b = r->bridge;
    for (;;) {
        if (r->len >= MAX_CLIPBOARD_BYTES) {
            break;
        }
        if (r->len == r->cap) {
            size_t next_cap = r->cap ? r->cap * 2 : 4096;
            if (next_cap > MAX_CLIPBOARD_BYTES) {
                next_cap = MAX_CLIPBOARD_BYTES;
            }
            uint8_t *grown = realloc(r->buf, next_cap);
            if (!grown) {
                cancel_clipboard_reader(b);
                return 0;
            }
            r->buf = grown;
            r->cap = next_cap;
        }
        ssize_t n = read(fd, r->buf + r->len, r->cap - r->len);
        if (n > 0) {
            r->len += (size_t)n;
            continue;
        }
        if (n < 0 && errno == EINTR) {
            continue;
        }
        if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK) &&
            !(mask & (WL_EVENT_HANGUP | WL_EVENT_ERROR))) {
            return 0;
        }
        break;
    }
    if (b->ctrl && r->len > 0) {
        rosetta_control_send_clipboard(b->ctrl, r->mime_type, r->buf, r->len);
    }
    cancel_clipboard_reader(b);
    return 0;
}

static const char *pick_text_mime(struct wlr_data_source *source) {
    char **mime;
    const char *fallback = NULL;
    wl_array_for_each(mime, &source->mime_types) {
        if (!*mime) {
            continue;
        }
        if (strcmp(*mime, "text/plain;charset=utf-8") == 0) {
            return *mime;
        }
        if (strcmp(*mime, "text/plain") == 0 || strcmp(*mime, "UTF8_STRING") == 0) {
            fallback = *mime;
        }
    }
    return fallback;
}

static void handle_set_selection(struct wl_listener *listener, void *data) {
    struct rosetta_seat_bridge *b = wl_container_of(listener, b, set_selection);
    if (!b->seat || !b->ctrl) {
        return;
    }
    struct wlr_data_source *src = b->seat->selection_source;
    if (!src || src->impl == &rosetta_data_source_impl) {
        return;
    }
    const char *mime = pick_text_mime(src);
    if (!mime) {
        return;
    }
    int fds[2];
    if (pipe2(fds, O_NONBLOCK | O_CLOEXEC) < 0) {
        return;
    }
    cancel_clipboard_reader(b);
    struct clipboard_reader *r = calloc(1, sizeof(*r));
    if (!r) {
        close(fds[0]);
        close(fds[1]);
        return;
    }
    r->bridge = b;
    r->fd = fds[0];
    r->mime_type = strdup(strcmp(mime, "UTF8_STRING") == 0 ? "text/plain;charset=utf-8" : mime);
    if (!r->mime_type) {
        close(fds[0]);
        close(fds[1]);
        free(r);
        return;
    }
    r->source = wl_event_loop_add_fd(b->loop, r->fd, WL_EVENT_READABLE, on_clipboard_pipe_readable,
                                     r);
    if (!r->source) {
        close(fds[0]);
        close(fds[1]);
        free(r->mime_type);
        free(r);
        return;
    }
    b->reader = r;
    wlr_data_source_send(src, mime, fds[1]);
}

static struct wlr_text_input_v3 *find_active_text_input(struct rosetta_seat_bridge *b) {
    if (!b->seat) {
        return NULL;
    }
    struct wlr_surface *focused = b->seat->keyboard_state.focused_surface;
    struct tracked_text_input *item;
    wl_list_for_each(item, &b->text_inputs, link) {
        if (item->ti->current_enabled &&
            (!focused || item->ti->focused_surface == focused)) {
            return item->ti;
        }
    }
    return NULL;
}

static void publish_ime_state(struct rosetta_seat_bridge *b) {
    if (!b->ctrl) {
        return;
    }
    struct wlr_text_input_v3 *ti = find_active_text_input(b);
    if (ti) {
        struct wlr_box box = ti->current.cursor_rectangle;
        b->ime_active_sent = true;
        rosetta_control_send_ime_state(b->ctrl, true, box.x, box.y, box.width, box.height);
    } else if (b->ime_active_sent) {
        b->ime_active_sent = false;
        rosetta_control_send_ime_state(b->ctrl, false, 0, 0, 0, 0);
    }
}

static void handle_ti_enable(struct wl_listener *listener, void *data) {
    struct tracked_text_input *item = wl_container_of(listener, item, enable);
    publish_ime_state(item->bridge);
}

static void handle_ti_commit(struct wl_listener *listener, void *data) {
    struct tracked_text_input *item = wl_container_of(listener, item, commit);
    publish_ime_state(item->bridge);
}

static void handle_ti_disable(struct wl_listener *listener, void *data) {
    struct tracked_text_input *item = wl_container_of(listener, item, disable);
    publish_ime_state(item->bridge);
}

static void handle_ti_destroy(struct wl_listener *listener, void *data) {
    struct tracked_text_input *item = wl_container_of(listener, item, destroy);
    struct rosetta_seat_bridge *b = item->bridge;
    wl_list_remove(&item->enable.link);
    wl_list_remove(&item->commit.link);
    wl_list_remove(&item->disable.link);
    wl_list_remove(&item->destroy.link);
    wl_list_remove(&item->link);
    free(item);
    publish_ime_state(b);
}

static void handle_new_text_input(struct wl_listener *listener, void *data) {
    struct rosetta_seat_bridge *b = wl_container_of(listener, b, ti_new);
    struct wlr_text_input_v3 *ti = data;
    struct tracked_text_input *item = calloc(1, sizeof(*item));
    if (!item) {
        return;
    }
    item->bridge = b;
    item->ti = ti;
    item->enable.notify = handle_ti_enable;
    item->commit.notify = handle_ti_commit;
    item->disable.notify = handle_ti_disable;
    item->destroy.notify = handle_ti_destroy;
    wl_signal_add(&ti->events.enable, &item->enable);
    wl_signal_add(&ti->events.commit, &item->commit);
    wl_signal_add(&ti->events.disable, &item->disable);
    wl_signal_add(&ti->events.destroy, &item->destroy);
    wl_list_insert(&b->text_inputs, &item->link);

    struct wlr_surface *focused = b->seat ? b->seat->keyboard_state.focused_surface : NULL;
    if (focused && wl_resource_get_client(focused->resource) ==
                       wl_resource_get_client(ti->resource)) {
        wlr_text_input_v3_send_enter(ti, focused);
    }
}

static void handle_kbd_focus_change(struct wl_listener *listener, void *data) {
    struct rosetta_seat_bridge *b = wl_container_of(listener, b, kbd_focus);
    struct wlr_seat_keyboard_focus_change_event *ev = data;
    struct wl_client *new_client =
        ev->new_surface ? wl_resource_get_client(ev->new_surface->resource) : NULL;
    struct tracked_text_input *item;
    wl_list_for_each(item, &b->text_inputs, link) {
        if (item->ti->focused_surface && item->ti->focused_surface != ev->new_surface) {
            wlr_text_input_v3_send_leave(item->ti);
        }
        if (ev->new_surface && wl_resource_get_client(item->ti->resource) == new_client &&
            item->ti->focused_surface != ev->new_surface) {
            wlr_text_input_v3_send_enter(item->ti, ev->new_surface);
        }
    }
    publish_ime_state(b);
}

static void handle_seat_destroy(struct wl_listener *listener, void *data) {
    struct rosetta_seat_bridge *b = wl_container_of(listener, b, seat_destroy);
    cancel_clipboard_reader(b);
    wl_list_remove(&b->seat_destroy.link);
    wl_list_remove(&b->set_selection.link);
    wl_list_remove(&b->kbd_focus.link);
    if (b->ti_mgr) {
        wl_list_remove(&b->ti_new.link);
        b->ti_mgr = NULL;
    }
    struct tracked_text_input *item, *tmp;
    wl_list_for_each_safe(item, tmp, &b->text_inputs, link) {
        wl_list_remove(&item->enable.link);
        wl_list_remove(&item->commit.link);
        wl_list_remove(&item->disable.link);
        wl_list_remove(&item->destroy.link);
        wl_list_remove(&item->link);
        free(item);
    }
    b->seat = NULL;
    b->display = NULL;
    b->loop = NULL;
    b->ime_active_sent = false;
}

void rosetta_seat_bridge_set_control(struct rosetta_control *ctrl) {
    g_bridge.ctrl = ctrl;
    if (!ctrl) {
        cancel_clipboard_reader(&g_bridge);
        g_bridge.ime_active_sent = false;
    }
}

void rosetta_seat_bridge_attach(struct wl_display *display, struct wlr_seat *seat) {
    if (!display || !seat || g_bridge.seat == seat) {
        return;
    }
    g_bridge.display = display;
    g_bridge.loop = wl_display_get_event_loop(display);
    g_bridge.seat = seat;
    wl_list_init(&g_bridge.text_inputs);

    g_bridge.seat_destroy.notify = handle_seat_destroy;
    wl_signal_add(&seat->events.destroy, &g_bridge.seat_destroy);
    g_bridge.set_selection.notify = handle_set_selection;
    wl_signal_add(&seat->events.set_selection, &g_bridge.set_selection);
    g_bridge.kbd_focus.notify = handle_kbd_focus_change;
    wl_signal_add(&seat->keyboard_state.events.focus_change, &g_bridge.kbd_focus);

    g_bridge.ti_mgr = wlr_text_input_manager_v3_create(display);
    if (g_bridge.ti_mgr) {
        g_bridge.ti_new.notify = handle_new_text_input;
        wl_signal_add(&g_bridge.ti_mgr->events.text_input, &g_bridge.ti_new);
    }
}

void rosetta_seat_bridge_on_clipboard(void *data, const char *mime_type, const uint8_t *bytes,
                                      size_t len) {
    struct rosetta_seat_bridge *b = &g_bridge;
    if (!b->seat || !b->display || !mime_type || len == 0 || len > MAX_CLIPBOARD_BYTES) {
        return;
    }
    struct rosetta_data_source *src = calloc(1, sizeof(*src));
    if (!src) {
        return;
    }
    src->bytes = malloc(len);
    if (!src->bytes) {
        free(src);
        return;
    }
    memcpy(src->bytes, bytes, len);
    src->len = len;
    wlr_data_source_init(&src->base, &rosetta_data_source_impl);
    add_mime_type(&src->base, mime_type);
    if (strncmp(mime_type, "text/plain", 10) == 0) {
        if (strcmp(mime_type, "text/plain;charset=utf-8") != 0) {
            add_mime_type(&src->base, "text/plain;charset=utf-8");
        }
        if (strcmp(mime_type, "text/plain") != 0) {
            add_mime_type(&src->base, "text/plain");
        }
        add_mime_type(&src->base, "UTF8_STRING");
    }
    wlr_seat_set_selection(b->seat, &src->base, wl_display_next_serial(b->display));
}

void rosetta_seat_bridge_on_ime_commit(void *data, const Rosetta__Display__ImeCommit *commit) {
    struct rosetta_seat_bridge *b = &g_bridge;
    if (!commit) {
        return;
    }
    struct wlr_text_input_v3 *ti = find_active_text_input(b);
    if (!ti) {
        return;
    }
    if (commit->delete_before > 0 || commit->delete_after > 0) {
        wlr_text_input_v3_send_delete_surrounding_text(
            ti, (uint32_t)(commit->delete_before > 0 ? commit->delete_before : 0),
            (uint32_t)(commit->delete_after > 0 ? commit->delete_after : 0));
    }
    if (commit->clear_preedit) {
        wlr_text_input_v3_send_preedit_string(ti, NULL, 0, 0);
    } else if (commit->preedit_text && commit->preedit_text[0] != '\0') {
        int32_t plen = (int32_t)strlen(commit->preedit_text);
        wlr_text_input_v3_send_preedit_string(ti, commit->preedit_text, plen, plen);
    }
    if (commit->commit_text && commit->commit_text[0] != '\0') {
        wlr_text_input_v3_send_commit_string(ti, commit->commit_text);
    }
    wlr_text_input_v3_send_done(ti);
}

void rosetta_seat_bridge_on_pointer_lock(bool locked) {
    if (g_bridge.ctrl) {
        rosetta_control_send_pointer_lock(g_bridge.ctrl, locked);
    }
}
