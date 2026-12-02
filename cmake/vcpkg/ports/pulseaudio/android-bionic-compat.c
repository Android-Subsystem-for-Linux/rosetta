/* Runtime Bionic API 26-32 compatibility for PulseAudio on Android.
 *
 * Delegates to libc.so via dlsym when running on newer Android releases
 * (API 28+ for pthread_mutexattr_setprotocol, API 33+ for backtrace), and
 * provides POSIX-compliant / _Unwind_Backtrace + dladdr fallbacks on older APIs.
 */
#define ROSETTA_PA_BIONIC_COMPAT_IMPL 1

#include <dlfcn.h>
#include <errno.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unwind.h>

typedef int (*setprotocol_fn)(pthread_mutexattr_t *, int);
typedef int (*backtrace_fn)(void **, int);
typedef char **(*backtrace_symbols_fn)(void *const *, int);

static pthread_once_t bionic_once = PTHREAD_ONCE_INIT;
static setprotocol_fn bionic_setprotocol = NULL;
static backtrace_fn bionic_backtrace = NULL;
static backtrace_symbols_fn bionic_backtrace_symbols = NULL;

static void resolve_bionic(void) {
    void *libc = dlopen("libc.so", RTLD_NOW | RTLD_LOCAL);
    if (!libc) {
        return;
    }
    bionic_setprotocol = (setprotocol_fn) dlsym(libc, "pthread_mutexattr_setprotocol");
    bionic_backtrace = (backtrace_fn) dlsym(libc, "backtrace");
    bionic_backtrace_symbols = (backtrace_symbols_fn) dlsym(libc, "backtrace_symbols");
}

int rosetta_pa_mutexattr_setprotocol(pthread_mutexattr_t *attr, int protocol) {
    pthread_once(&bionic_once, resolve_bionic);
    if (bionic_setprotocol) {
        return bionic_setprotocol(attr, protocol);
    }
    if (protocol == PTHREAD_PRIO_NONE) {
        return 0;
    }
    if (protocol == PTHREAD_PRIO_INHERIT) {
        return ENOTSUP;
    }
    return EINVAL;
}

struct unwind_state {
    void **frames;
    int count;
    int used;
};

static _Unwind_Reason_Code unwind_step(struct _Unwind_Context *ctx, void *arg) {
    struct unwind_state *state = (struct unwind_state *) arg;
    uintptr_t ip = _Unwind_GetIP(ctx);
    if (!ip) {
        return _URC_NO_REASON;
    }
    if (state->used >= state->count) {
        return _URC_END_OF_STACK;
    }
    state->frames[state->used++] = (void *) ip;
    return _URC_NO_REASON;
}

int rosetta_pa_backtrace(void **frames, int count) {
    if (count <= 0) {
        return 0;
    }
    pthread_once(&bionic_once, resolve_bionic);
    if (bionic_backtrace) {
        return bionic_backtrace(frames, count);
    }
    struct unwind_state state = { frames, count, 0 };
    _Unwind_Backtrace(unwind_step, &state);
    return state.used;
}

static size_t format_frame(void *addr, char *buf, size_t cap) {
    Dl_info info;
    memset(&info, 0, sizeof(info));
    if (dladdr(addr, &info) != 0) {
        const char *fname = info.dli_fname ? info.dli_fname : "";
        if (info.dli_sname) {
            uintptr_t delta = (uintptr_t) addr - (uintptr_t) info.dli_saddr;
            int n = snprintf(buf, cap, "%s(%s+0x%zx) [%p]", fname, info.dli_sname,
                             (size_t) delta, addr);
            return n > 0 ? (size_t) n : 0;
        }
        int n = snprintf(buf, cap, "%s [%p]", fname, addr);
        return n > 0 ? (size_t) n : 0;
    }
    int n = snprintf(buf, cap, " [%p]", addr);
    return n > 0 ? (size_t) n : 0;
}

char **rosetta_pa_backtrace_symbols(void *const *frames, int count) {
    if (count <= 0) {
        return NULL;
    }
    pthread_once(&bionic_once, resolve_bionic);
    if (bionic_backtrace_symbols) {
        return bionic_backtrace_symbols(frames, count);
    }
    size_t n = (size_t) count;
    if (n > SIZE_MAX / sizeof(char *)) {
        return NULL;
    }
    size_t table_bytes = n * sizeof(char *);
    size_t text_bytes = 0;
    for (size_t i = 0; i < n; i++) {
        size_t len = format_frame(frames[i], NULL, 0) + 1;
        if (len > SIZE_MAX - text_bytes) {
            return NULL;
        }
        text_bytes += len;
    }
    if (text_bytes > SIZE_MAX - table_bytes) {
        return NULL;
    }
    char **table = (char **) malloc(table_bytes + text_bytes);
    if (!table) {
        return NULL;
    }
    char *cursor = (char *) (table + n);
    size_t remaining = text_bytes;
    for (size_t i = 0; i < n; i++) {
        table[i] = cursor;
        size_t written = format_frame(frames[i], cursor, remaining) + 1;
        cursor += written;
        remaining -= written;
    }
    return table;
}
