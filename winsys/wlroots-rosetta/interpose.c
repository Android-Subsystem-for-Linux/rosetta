#include "rosetta_wlr.h"

#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <wlr/backend/multi.h>
#include <wlr/types/wlr_seat.h>

struct wlr_pointer_constraint_v1;

#define ROSETTA_EXPORT __attribute__((visibility("default")))

static bool env_selects_rosetta(const char *var_name) {
    const char *val = getenv(var_name);
    return val && strstr(val, "rosetta") != NULL;
}

static void strip_self_from_ld_preload(void) {
    const char *preload = getenv("LD_PRELOAD");
    if (!preload || !strstr(preload, "libwlroots-rosetta.so")) {
        return;
    }
    char *copy = strdup(preload);
    if (!copy) {
        return;
    }
    char *out = calloc(strlen(preload) + 1, 1);
    if (!out) {
        free(copy);
        return;
    }
    char *saveptr = NULL;
    for (char *tok = strtok_r(copy, ": ", &saveptr); tok != NULL;
         tok = strtok_r(NULL, ": ", &saveptr)) {
        if (strstr(tok, "libwlroots-rosetta.so")) {
            continue;
        }
        if (out[0] != '\0') {
            strcat(out, ":");
        }
        strcat(out, tok);
    }
    if (out[0] == '\0') {
        unsetenv("LD_PRELOAD");
    } else {
        setenv("LD_PRELOAD", out, 1);
    }
    free(out);
    free(copy);
}

static void expose_graphics_lib_path(void) {
    const char *dir = getenv("ROSETTA_GRAPHICS_LIB");
    if (!dir || dir[0] == '\0') {
        return;
    }
    const char *cur = getenv("LD_LIBRARY_PATH");
    if (!cur || cur[0] == '\0') {
        setenv("LD_LIBRARY_PATH", dir, 1);
    } else if (!strstr(cur, dir)) {
        size_t len = strlen(dir) + 1 + strlen(cur) + 1;
        char *buf = malloc(len);
        if (buf) {
            snprintf(buf, len, "%s:%s", dir, cur);
            setenv("LD_LIBRARY_PATH", buf, 1);
            free(buf);
        }
    }
    unsetenv("ROSETTA_GRAPHICS_LIB");
}

static void find_rosetta_subbackend(struct wlr_backend *sub, void *data) {
    struct wlr_backend **out = data;
    if (!*out && rosetta_backend_is_rosetta(sub)) {
        *out = sub;
    }
}

static struct wlr_backend *unwrap_rosetta_backend(struct wlr_backend *backend) {
    if (!backend) {
        return NULL;
    }
    if (rosetta_backend_is_rosetta(backend)) {
        return backend;
    }
    if (wlr_backend_is_multi(backend)) {
        struct wlr_backend *found = NULL;
        wlr_multi_for_each_backend(backend, find_rosetta_subbackend, &found);
        return found;
    }
    return NULL;
}

ROSETTA_EXPORT struct wlr_backend *wlr_backend_autocreate(struct wl_display *display,
                                                          struct wlr_session **session_ptr) {
    if (env_selects_rosetta("WLR_BACKENDS")) {
        strip_self_from_ld_preload();
        expose_graphics_lib_path();
        if (session_ptr) {
            *session_ptr = NULL;
        }
        struct wlr_backend *multi = wlr_multi_backend_create(display);
        if (!multi) {
            return NULL;
        }
        struct wlr_backend *rosetta = rosetta_backend_create(display);
        if (!rosetta) {
            wlr_backend_destroy(multi);
            return NULL;
        }
        if (!wlr_multi_backend_add(multi, rosetta)) {
            wlr_backend_destroy(rosetta);
            wlr_backend_destroy(multi);
            return NULL;
        }
        return multi;
    }
    typedef struct wlr_backend *(*orig_fn)(struct wl_display *, struct wlr_session **);
    orig_fn next = (orig_fn)dlsym(RTLD_NEXT, "wlr_backend_autocreate");
    return next ? next(display, session_ptr) : NULL;
}

ROSETTA_EXPORT struct wlr_renderer *wlr_renderer_autocreate(struct wlr_backend *backend) {
    struct wlr_backend *rosetta = unwrap_rosetta_backend(backend);
    if (rosetta) {
        return rosetta_renderer_create(rosetta_backend_control(rosetta),
                                       rosetta_backend_bgra_supported(rosetta));
    }
    typedef struct wlr_renderer *(*orig_fn)(struct wlr_backend *);
    orig_fn next = (orig_fn)dlsym(RTLD_NEXT, "wlr_renderer_autocreate");
    return next ? next(backend) : NULL;
}

ROSETTA_EXPORT struct wlr_allocator *wlr_allocator_autocreate(struct wlr_backend *backend,
                                                              struct wlr_renderer *renderer) {
    if (unwrap_rosetta_backend(backend) || rosetta_renderer_is_rosetta(renderer)) {
        return rosetta_allocator_create();
    }
    typedef struct wlr_allocator *(*orig_fn)(struct wlr_backend *, struct wlr_renderer *);
    orig_fn next = (orig_fn)dlsym(RTLD_NEXT, "wlr_allocator_autocreate");
    return next ? next(backend, renderer) : NULL;
}

ROSETTA_EXPORT bool wlr_renderer_init_wl_display(struct wlr_renderer *renderer,
                                                 struct wl_display *wl_display) {
    if (rosetta_renderer_is_rosetta(renderer)) {
        if (!wlr_shm_create_with_renderer(wl_display, 1, renderer)) {
            fprintf(stderr, "wlroots-rosetta: wlr_shm_create_with_renderer failed\n");
            return false;
        }
        if (!rosetta_gfxstream_global_create(wl_display)) {
            fprintf(stderr, "wlroots-rosetta: rosetta_gfxstream_global_create failed\n");
            return false;
        }
        return true;
    }
    typedef bool (*orig_fn)(struct wlr_renderer *, struct wl_display *);
    orig_fn next = (orig_fn)dlsym(RTLD_NEXT, "wlr_renderer_init_wl_display");
    return next ? next(renderer, wl_display) : false;
}

ROSETTA_EXPORT struct wlr_seat *wlr_seat_create(struct wl_display *display, const char *name) {
    typedef struct wlr_seat *(*orig_fn)(struct wl_display *, const char *);
    orig_fn next = (orig_fn)dlsym(RTLD_NEXT, "wlr_seat_create");
    struct wlr_seat *seat = next ? next(display, name) : NULL;
    if (seat && env_selects_rosetta("WLR_BACKENDS")) {
        rosetta_seat_bridge_attach(display, seat);
    }
    return seat;
}

ROSETTA_EXPORT void
wlr_pointer_constraint_v1_send_activated(struct wlr_pointer_constraint_v1 *constraint) {
    typedef void (*orig_fn)(struct wlr_pointer_constraint_v1 *);
    orig_fn next = (orig_fn)dlsym(RTLD_NEXT, "wlr_pointer_constraint_v1_send_activated");
    if (next) {
        next(constraint);
    }
    if (env_selects_rosetta("WLR_BACKENDS")) {
        rosetta_seat_bridge_on_pointer_lock(true);
    }
}

ROSETTA_EXPORT void
wlr_pointer_constraint_v1_send_deactivated(struct wlr_pointer_constraint_v1 *constraint) {
    typedef void (*orig_fn)(struct wlr_pointer_constraint_v1 *);
    orig_fn next = (orig_fn)dlsym(RTLD_NEXT, "wlr_pointer_constraint_v1_send_deactivated");
    if (next) {
        next(constraint);
    }
    if (env_selects_rosetta("WLR_BACKENDS")) {
        rosetta_seat_bridge_on_pointer_lock(false);
    }
}
