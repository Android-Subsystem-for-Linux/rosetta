#include "bridge.hpp"

#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>

#include <array>
#include <cerrno>
#include <cstdarg>
#include <cstdio>
#include <cstring>
#include <memory>
#include <optional>
#include <string>
#include <type_traits>
#include <utility>
#include <vector>

#include "bhook_cxxbridge.h"
#include "bytehook.h"

namespace asl::bhook {
namespace {

static_assert(sizeof(mode_t) <= sizeof(unsigned int), "mode_t must promote to unsigned int");

::rust::Slice<const uint8_t> cstr_slice(const char* s) noexcept {
  return {reinterpret_cast<const uint8_t*>(s), std::strlen(s)};
}

bool match_caller_prefix(const char* caller_path_name, void* arg) noexcept {
  if (caller_path_name == nullptr || arg == nullptr)
    return false;
  const char* slash = std::strrchr(caller_path_name, '/');
  const char* basename = slash != nullptr ? slash + 1 : caller_path_name;
  for (const std::string& prefix : *static_cast<const std::vector<std::string>*>(arg)) {
    if (!prefix.empty() && std::strncmp(basename, prefix.c_str(), prefix.size()) == 0)
      return true;
  }
  return false;
}

std::optional<FILE*> try_virtual_fopen(const char* pathname, const char* mode) noexcept {
  if (pathname == nullptr || pathname[0] != '/' || mode == nullptr)
    return std::nullopt;
  const int saved = errno;
  const OpenOutcome o = rust_on_fopen(cstr_slice(pathname), cstr_slice(mode));
  if (o.kind == ActionKind::Fd) {
    FILE* fp = ::fdopen(o.fd, mode);
    if (fp == nullptr) {
      const int err = errno;
      ::close(o.fd);
      errno = err;
    }
    return fp;
  }
  if (o.kind == ActionKind::Error) {
    errno = o.err_no;
    return nullptr;
  }
  errno = saved;
  return std::nullopt;
}

std::optional<int> try_virtual_open(const char* pathname, int flags) noexcept {
  if (pathname == nullptr || pathname[0] != '/')
    return std::nullopt;
  const int saved = errno;
  const bool wants_write = (flags & O_ACCMODE) != O_RDONLY ||
                           (flags & (O_CREAT | O_TRUNC | O_APPEND)) != 0 ||
                           (flags & O_TMPFILE) == O_TMPFILE;
  const OpenOutcome o = rust_on_open(cstr_slice(pathname), !wants_write, (flags & O_CLOEXEC) != 0,
                                     (flags & O_DIRECTORY) != 0);
  if (o.kind == ActionKind::Fd)
    return o.fd;
  if (o.kind == ActionKind::Error) {
    errno = o.err_no;
    return -1;
  }
  errno = saved;
  return std::nullopt;
}

template <typename StatT>
std::optional<int> try_virtual_stat(const char* pathname, StatT* statbuf) noexcept {
  if (pathname == nullptr || pathname[0] != '/')
    return std::nullopt;
  const int saved = errno;
  const StatOutcome o = rust_on_stat(cstr_slice(pathname));
  if (o.kind == ActionKind::Ok) {
    if (statbuf == nullptr) {
      errno = EFAULT;
      return -1;
    }
    std::memset(statbuf, 0, sizeof(StatT));
    statbuf->st_dev = 1;
    statbuf->st_ino = static_cast<decltype(statbuf->st_ino)>(o.ino);
    statbuf->st_mode = static_cast<decltype(statbuf->st_mode)>(o.mode);
    statbuf->st_nlink = S_ISDIR(o.mode) ? 2 : 1;
    statbuf->st_size = static_cast<decltype(statbuf->st_size)>(o.size);
    statbuf->st_blksize = 4096;
    statbuf->st_blocks = static_cast<decltype(statbuf->st_blocks)>((o.size + 511u) / 512u);
    return 0;
  }
  if (o.kind == ActionKind::Error) {
    errno = o.err_no;
    return -1;
  }
  errno = saved;
  return std::nullopt;
}

std::optional<int> try_virtual_access(const char* pathname, int mode) noexcept {
  if (pathname == nullptr || pathname[0] != '/')
    return std::nullopt;
  const int saved = errno;
  const AccessOutcome o = rust_on_access(cstr_slice(pathname), mode);
  if (o.kind == ActionKind::Ok)
    return 0;
  if (o.kind == ActionKind::Error) {
    errno = o.err_no;
    return -1;
  }
  errno = saved;
  return std::nullopt;
}

// Each hooked symbol gets a distinct proxy address (`template <int Tag>`) for
// `bytehook_get_prev_func`, and keeps `BYTEHOOK_STACK_SCOPE()` directly inside the proxy frame so
// `__builtin_return_address(0)` captures the actual caller.
template <int Tag>
using StatBufT = std::conditional_t<Tag == 0, struct stat, struct stat64>;

template <int Tag>
FILE* proxy_fopen(const char* pathname, const char* mode) {
  BYTEHOOK_STACK_SCOPE();
  if (auto r = try_virtual_fopen(pathname, mode))
    return *r;
  return BYTEHOOK_CALL_PREV(proxy_fopen<Tag>, pathname, mode);
}

template <int Tag>
int proxy_open(const char* pathname, int flags, ...) {
  BYTEHOOK_STACK_SCOPE();
  const bool has_mode = (flags & O_CREAT) != 0 || (flags & O_TMPFILE) == O_TMPFILE;
  mode_t mode = 0;
  if (has_mode) {
    va_list ap;
    va_start(ap, flags);
    mode = static_cast<mode_t>(va_arg(ap, unsigned int));
    va_end(ap);
  }
  if (auto r = try_virtual_open(pathname, flags))
    return *r;
  return has_mode ? BYTEHOOK_CALL_PREV(proxy_open<Tag>, pathname, flags, mode)
                  : BYTEHOOK_CALL_PREV(proxy_open<Tag>, pathname, flags);
}

int proxy_open_2(const char* pathname, int flags) {
  BYTEHOOK_STACK_SCOPE();
  if (auto r = try_virtual_open(pathname, flags))
    return *r;
  return BYTEHOOK_CALL_PREV(proxy_open_2, pathname, flags);
}

template <int Tag>
int proxy_openat(int dirfd, const char* pathname, int flags, ...) {
  BYTEHOOK_STACK_SCOPE();
  const bool has_mode = (flags & O_CREAT) != 0 || (flags & O_TMPFILE) == O_TMPFILE;
  mode_t mode = 0;
  if (has_mode) {
    va_list ap;
    va_start(ap, flags);
    mode = static_cast<mode_t>(va_arg(ap, unsigned int));
    va_end(ap);
  }
  if (auto r = try_virtual_open(pathname, flags))
    return *r;
  return has_mode ? BYTEHOOK_CALL_PREV(proxy_openat<Tag>, dirfd, pathname, flags, mode)
                  : BYTEHOOK_CALL_PREV(proxy_openat<Tag>, dirfd, pathname, flags);
}

int proxy_openat_2(int dirfd, const char* pathname, int flags) {
  BYTEHOOK_STACK_SCOPE();
  if (auto r = try_virtual_open(pathname, flags))
    return *r;
  return BYTEHOOK_CALL_PREV(proxy_openat_2, dirfd, pathname, flags);
}

template <int Tag>
int proxy_stat(const char* pathname, StatBufT<Tag>* statbuf) {
  BYTEHOOK_STACK_SCOPE();
  if (auto r = try_virtual_stat(pathname, statbuf))
    return *r;
  return BYTEHOOK_CALL_PREV(proxy_stat<Tag>, pathname, statbuf);
}

template <int Tag>
int proxy_fstatat(int dirfd, const char* pathname, StatBufT<Tag>* statbuf, int flags) {
  BYTEHOOK_STACK_SCOPE();
  if (auto r = try_virtual_stat(pathname, statbuf))
    return *r;
  return BYTEHOOK_CALL_PREV(proxy_fstatat<Tag>, dirfd, pathname, statbuf, flags);
}

int proxy_access(const char* pathname, int mode) {
  BYTEHOOK_STACK_SCOPE();
  if (auto r = try_virtual_access(pathname, mode))
    return *r;
  return BYTEHOOK_CALL_PREV(proxy_access, pathname, mode);
}

int proxy_faccessat(int dirfd, const char* pathname, int mode, int flags) {
  BYTEHOOK_STACK_SCOPE();
  if (auto r = try_virtual_access(pathname, mode))
    return *r;
  return BYTEHOOK_CALL_PREV(proxy_faccessat, dirfd, pathname, mode, flags);
}

void unhook_all(std::vector<void*>& stubs) noexcept {
  for (void* stub : stubs) {
    if (stub != nullptr)
      (void)::bytehook_unhook(stub);
  }
  stubs.clear();
}

InstallOutcome fail_install(const std::string& msg) noexcept {
  return InstallOutcome{false, ::rust::String(msg), nullptr};
}

}  // namespace

HookSet::HookSet(std::unique_ptr<std::vector<std::string>> caller_prefixes,
                 std::vector<void*> stubs) noexcept
    : caller_prefixes_(std::move(caller_prefixes)), stubs_(std::move(stubs)) {}

HookSet::~HookSet() noexcept {
  unhook_all(stubs_);
}

InstallOutcome install_partial_posix_io_hooks(
    ::rust::Slice<const ::rust::Str> caller_prefixes) noexcept {
  if (caller_prefixes.empty())
    return fail_install("caller_prefixes must not be empty");
  const int mode = ::bytehook_get_mode();
  if (mode != BYTEHOOK_MODE_AUTOMATIC) {
    return fail_install("ByteHook must be initialized in BYTEHOOK_MODE_AUTOMATIC (got mode=" +
                        std::to_string(mode) + ")");
  }

  auto prefixes = std::make_unique<std::vector<std::string>>();
  prefixes->reserve(caller_prefixes.size());
  for (const ::rust::Str& item : caller_prefixes) {
    if (item.empty())
      return fail_install("caller prefix must not be empty");
    prefixes->emplace_back(item.data(), item.size());
  }

  const std::array<std::pair<const char*, void*>, 14> specs = {{
      {"fopen", reinterpret_cast<void*>(&proxy_fopen<0>)},
      {"fopen64", reinterpret_cast<void*>(&proxy_fopen<1>)},
      {"open", reinterpret_cast<void*>(&proxy_open<0>)},
      {"open64", reinterpret_cast<void*>(&proxy_open<1>)},
      {"__open_2", reinterpret_cast<void*>(&proxy_open_2)},
      {"openat", reinterpret_cast<void*>(&proxy_openat<0>)},
      {"openat64", reinterpret_cast<void*>(&proxy_openat<1>)},
      {"__openat_2", reinterpret_cast<void*>(&proxy_openat_2)},
      {"stat", reinterpret_cast<void*>(&proxy_stat<0>)},
      {"stat64", reinterpret_cast<void*>(&proxy_stat<1>)},
      {"fstatat", reinterpret_cast<void*>(&proxy_fstatat<0>)},
      {"fstatat64", reinterpret_cast<void*>(&proxy_fstatat<1>)},
      {"access", reinterpret_cast<void*>(&proxy_access)},
      {"faccessat", reinterpret_cast<void*>(&proxy_faccessat)},
  }};

  std::vector<void*> stubs;
  stubs.reserve(specs.size());
  for (const auto& [sym_name, proxy_fn] : specs) {
    // Pass `callee_path_name = nullptr` to match APEX libc (`/apex/.../libc.so`) across API levels.
    bytehook_stub_t stub = ::bytehook_hook_partial(&match_caller_prefix, prefixes.get(), nullptr,
                                                   sym_name, proxy_fn, nullptr, nullptr);
    if (stub == nullptr) {
      unhook_all(stubs);
      return fail_install(std::string("bytehook_hook_partial failed for symbol '") + sym_name +
                          "' (ensure ByteHook.init() succeeded)");
    }
    stubs.push_back(stub);
  }

  return InstallOutcome{
      true,
      ::rust::String(),
      std::make_unique<HookSet>(std::move(prefixes), std::move(stubs)),
  };
}

}  // namespace asl::bhook
