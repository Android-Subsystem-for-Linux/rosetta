/* Runtime Bionic API 29-32 compatibility for <execinfo.h>.
 *
 * Delegates to libc.so via dlsym when running on Android API 33+ and falls back
 * to _Unwind_Backtrace + dladdr on API 29-32.
 */
#include <dlfcn.h>
#include <errno.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <unwind.h>

typedef int (*backtrace_fn)(void**, int);
typedef char** (*backtrace_symbols_fn)(void* const*, int);
typedef void (*backtrace_symbols_fd_fn)(void* const*, int, int);

static pthread_once_t bionic_once = PTHREAD_ONCE_INIT;
static backtrace_fn bionic_backtrace = NULL;
static backtrace_symbols_fn bionic_backtrace_symbols = NULL;
static backtrace_symbols_fd_fn bionic_backtrace_symbols_fd = NULL;

static void resolve_bionic(void) {
  void* libc = dlopen("libc.so", RTLD_NOW | RTLD_LOCAL | RTLD_NOLOAD);
  if (!libc) {
    libc = dlopen("libc.so", RTLD_NOW | RTLD_LOCAL);
  }
  if (!libc) {
    return;
  }
  bionic_backtrace = (backtrace_fn)dlsym(libc, "backtrace");
  bionic_backtrace_symbols = (backtrace_symbols_fn)dlsym(libc, "backtrace_symbols");
  bionic_backtrace_symbols_fd = (backtrace_symbols_fd_fn)dlsym(libc, "backtrace_symbols_fd");
}

__attribute__((constructor)) static void preload_bionic(void) {
  pthread_once(&bionic_once, resolve_bionic);
}

struct unwind_state {
  void** frames;
  int count;
  int used;
};

static _Unwind_Reason_Code unwind_step(struct _Unwind_Context* ctx, void* arg) {
  struct unwind_state* state = (struct unwind_state*)arg;
  uintptr_t ip = _Unwind_GetIP(ctx);
  if (!ip) {
    return _URC_NO_REASON;
  }
  if (state->used >= state->count) {
    return _URC_END_OF_STACK;
  }
  state->frames[state->used++] = (void*)ip;
  return _URC_NO_REASON;
}

static size_t format_frame_info(void* addr, int has_info, const Dl_info* info, char* buf,
                                size_t cap) {
  if (has_info) {
    const char* fname = info->dli_fname ? info->dli_fname : "";
    if (info->dli_sname) {
      uintptr_t delta = (uintptr_t)addr - (uintptr_t)info->dli_saddr;
      int n = snprintf(buf, cap, "%s(%s+0x%zx) [%p]", fname, info->dli_sname, (size_t)delta, addr);
      return n > 0 ? (size_t)n : 0;
    }
    int n = snprintf(buf, cap, "%s [%p]", fname, addr);
    return n > 0 ? (size_t)n : 0;
  }
  int n = snprintf(buf, cap, " [%p]", addr);
  return n > 0 ? (size_t)n : 0;
}

static size_t format_frame(void* addr, char* buf, size_t cap) {
  Dl_info info;
  memset(&info, 0, sizeof(info));
  int has_info = dladdr(addr, &info) != 0;
  return format_frame_info(addr, has_info, &info, buf, cap);
}

static void write_all(int fd, const char* buf, size_t len) {
  size_t off = 0;
  while (off < len) {
    ssize_t written = write(fd, buf + off, len - off);
    if (written < 0) {
      if (errno == EINTR) {
        continue;
      }
      return;
    }
    if (written == 0) {
      return;
    }
    off += (size_t)written;
  }
}

int bionic_compat_backtrace(void** frames, int count) {
  if (count <= 0) {
    return 0;
  }
  pthread_once(&bionic_once, resolve_bionic);
  if (bionic_backtrace) {
    return bionic_backtrace(frames, count);
  }
  struct unwind_state state = {frames, count, 0};
  _Unwind_Backtrace(unwind_step, &state);
  return state.used;
}

char** bionic_compat_backtrace_symbols(void* const* frames, int count) {
  if (count <= 0) {
    return NULL;
  }
  pthread_once(&bionic_once, resolve_bionic);
  if (bionic_backtrace_symbols) {
    return bionic_backtrace_symbols(frames, count);
  }
  size_t n = (size_t)count;
  if (n > SIZE_MAX / sizeof(char*) || n > SIZE_MAX / sizeof(size_t)) {
    return NULL;
  }
  size_t table_bytes = n * sizeof(char*);
  size_t init_text = (n <= (SIZE_MAX - table_bytes) / 64) ? (n * 64) : 0;
  size_t cap = table_bytes + init_text;
  char* buf = (char*)malloc(cap);
  if (!buf) {
    return NULL;
  }
  size_t* offsets = (size_t*)malloc(n * sizeof(size_t));
  if (!offsets) {
    free(buf);
    return NULL;
  }
  size_t used = table_bytes;
  for (size_t i = 0; i < n; i++) {
    Dl_info info;
    memset(&info, 0, sizeof(info));
    int has_info = dladdr(frames[i], &info) != 0;
    size_t remaining = cap - used;
    size_t needed =
        format_frame_info(frames[i], has_info, &info, remaining > 0 ? buf + used : NULL, remaining);
    if (needed >= remaining) {
      if (needed > SIZE_MAX - 1 - used) {
        free(offsets);
        free(buf);
        return NULL;
      }
      size_t required = used + needed + 1;
      size_t next_cap = cap > 0 ? cap : required;
      while (next_cap < required) {
        if (next_cap > SIZE_MAX / 2) {
          next_cap = required;
          break;
        }
        next_cap *= 2;
      }
      char* grown = (char*)realloc(buf, next_cap);
      if (!grown) {
        free(offsets);
        free(buf);
        return NULL;
      }
      buf = grown;
      cap = next_cap;
      remaining = cap - used;
      needed = format_frame_info(frames[i], has_info, &info, buf + used, remaining);
    }
    offsets[i] = used;
    size_t step = (needed < remaining) ? (needed + 1) : remaining;
    used += step;
  }
  char** table = (char**)buf;
  for (size_t i = 0; i < n; i++) {
    table[i] = buf + offsets[i];
  }
  free(offsets);
  return table;
}

void bionic_compat_backtrace_symbols_fd(void* const* frames, int count, int fd) {
  if (count <= 0) {
    return;
  }
  pthread_once(&bionic_once, resolve_bionic);
  if (bionic_backtrace_symbols_fd) {
    bionic_backtrace_symbols_fd(frames, count, fd);
    return;
  }
  char line[512];
  for (int i = 0; i < count; i++) {
    size_t n = format_frame(frames[i], line, sizeof(line) - 1);
    size_t len = n < sizeof(line) - 1 ? n : sizeof(line) - 2;
    line[len++] = '\n';
    write_all(fd, line, len);
  }
}
