// devtools:sys —— quickjs-libc 未覆盖的最小操作系统原语（非阻塞 socket、chmod、随机字节、退出码）。
// 协议、超时、连接重试与文件高级接口全部留在 TypeScript（ts/node/*）。

#include <arpa/inet.h>
#include <fcntl.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

#include <atomic>
#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

#include "devtools_module.h"

#if defined(__COSMOPOLITAN__)
#include <cosmo.h>
#endif

namespace {

using devtools::DevToolsBytes;
using devtools::DevToolsThrowErrno;

std::atomic<int> g_exit_code{0};

bool SetFdFlags(int fd, bool nonblock) {
  int cloexec = fcntl(fd, F_GETFD, 0);
  if (cloexec >= 0) {
    fcntl(fd, F_SETFD, cloexec | FD_CLOEXEC);
  }
  int flags = fcntl(fd, F_GETFL, 0);
  if (flags < 0) {
    return false;
  }
  int next = nonblock ? (flags | O_NONBLOCK) : (flags & ~O_NONBLOCK);
  return fcntl(fd, F_SETFL, next) == 0;
}

bool FormatSocketAddress(const sockaddr_storage& addr, std::string* host, int* port) {
  char buf[INET6_ADDRSTRLEN] = {};
  if (addr.ss_family == AF_INET) {
    const auto* v4 = reinterpret_cast<const sockaddr_in*>(&addr);
    if (inet_ntop(AF_INET, &v4->sin_addr, buf, sizeof(buf)) == nullptr) {
      return false;
    }
    *host = buf;
    *port = ntohs(v4->sin_port);
    return true;
  }
  if (addr.ss_family == AF_INET6) {
    const auto* v6 = reinterpret_cast<const sockaddr_in6*>(&addr);
    if (inet_ntop(AF_INET6, &v6->sin6_addr, buf, sizeof(buf)) == nullptr) {
      return false;
    }
    *host = buf;
    *port = ntohs(v6->sin6_port);
    return true;
  }
  return false;
}

// listenTcp(host, port, backlog) -> { fd, address, port }
JSValue JsListenTcp(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  const char* host = argc > 0 && JS_IsString(argv[0]) ? JS_ToCString(ctx, argv[0]) : nullptr;
  int32_t port = 0;
  int32_t backlog = 128;
  if (argc > 1 && JS_ToInt32(ctx, &port, argv[1]) < 0) {
    if (host != nullptr) {
      JS_FreeCString(ctx, host);
    }
    return JS_EXCEPTION;
  }
  if (argc > 2 && !JS_IsUndefined(argv[2]) && JS_ToInt32(ctx, &backlog, argv[2]) < 0) {
    if (host != nullptr) {
      JS_FreeCString(ctx, host);
    }
    return JS_EXCEPTION;
  }

  struct addrinfo hints = {};
  hints.ai_family = AF_UNSPEC;
  hints.ai_socktype = SOCK_STREAM;
  hints.ai_flags = AI_PASSIVE;
  char service[16];
  snprintf(service, sizeof(service), "%d", port);

  struct addrinfo* res = nullptr;
  int rc = getaddrinfo(host, service, &hints, &res);
  if (host != nullptr) {
    JS_FreeCString(ctx, host);
  }
  if (rc != 0) {
    return JS_ThrowInternalError(ctx, "listenTcp: %s", gai_strerror(rc));
  }

  int fd = -1;
  int saved = EADDRNOTAVAIL;
  for (struct addrinfo* it = res; it != nullptr; it = it->ai_next) {
    fd = socket(it->ai_family, it->ai_socktype, it->ai_protocol);
    if (fd < 0) {
      saved = errno;
      continue;
    }
    int on = 1;
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &on, sizeof(on));
    if (it->ai_family == AF_INET6) {
      setsockopt(fd, IPPROTO_IPV6, IPV6_V6ONLY, &on, sizeof(on));
    }
    if (bind(fd, it->ai_addr, it->ai_addrlen) == 0 && listen(fd, backlog) == 0) {
      break;
    }
    saved = errno;
    close(fd);
    fd = -1;
  }
  freeaddrinfo(res);
  if (fd < 0) {
    return DevToolsThrowErrno(ctx, "listenTcp", saved);
  }
  if (!SetFdFlags(fd, true)) {
    saved = errno;
    close(fd);
    return DevToolsThrowErrno(ctx, "listenTcp: fcntl", saved);
  }

  struct sockaddr_storage bound = {};
  socklen_t bound_len = sizeof(bound);
  std::string bound_host = "127.0.0.1";
  int bound_port = port;
  if (getsockname(fd, reinterpret_cast<struct sockaddr*>(&bound), &bound_len) == 0) {
    FormatSocketAddress(bound, &bound_host, &bound_port);
  }

  JSValue out = JS_NewObject(ctx);
  JS_SetPropertyStr(ctx, out, "fd", JS_NewInt32(ctx, fd));
  JS_SetPropertyStr(ctx, out, "address",
                    JS_NewStringLen(ctx, bound_host.data(), bound_host.size()));
  JS_SetPropertyStr(ctx, out, "port", JS_NewInt32(ctx, bound_port));
  return out;
}

// listenUnix(path, backlog) -> fd（清理遗留 socket 文件由 TS 层检查 S_IFSOCK 后完成）
JSValue JsListenUnix(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  const char* path = argc > 0 ? JS_ToCString(ctx, argv[0]) : nullptr;
  if (path == nullptr) {
    return JS_ThrowTypeError(ctx, "listenUnix: path required");
  }
  int32_t backlog = 128;
  if (argc > 1 && !JS_IsUndefined(argv[1]) && JS_ToInt32(ctx, &backlog, argv[1]) < 0) {
    JS_FreeCString(ctx, path);
    return JS_EXCEPTION;
  }

  struct sockaddr_un addr = {};
  addr.sun_family = AF_UNIX;
  if (strlen(path) >= sizeof(addr.sun_path)) {
    JS_FreeCString(ctx, path);
    return DevToolsThrowErrno(ctx, "listenUnix", ENAMETOOLONG);
  }
  strcpy(addr.sun_path, path);
  JS_FreeCString(ctx, path);

  int fd = socket(AF_UNIX, SOCK_STREAM, 0);
  if (fd < 0) {
    return DevToolsThrowErrno(ctx, "listenUnix: socket");
  }
  if (bind(fd, reinterpret_cast<struct sockaddr*>(&addr), sizeof(addr)) != 0 ||
      listen(fd, backlog) != 0) {
    int saved = errno;
    close(fd);
    return DevToolsThrowErrno(ctx, "listenUnix: bind", saved);
  }
  if (!SetFdFlags(fd, true)) {
    int saved = errno;
    close(fd);
    return DevToolsThrowErrno(ctx, "listenUnix: fcntl", saved);
  }
  return JS_NewInt32(ctx, fd);
}

// accept(fd) -> fd | null
JSValue JsAccept(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  int32_t fd = -1;
  if (argc < 1 || JS_ToInt32(ctx, &fd, argv[0]) < 0) {
    return JS_EXCEPTION;
  }
  struct sockaddr_storage peer = {};
  socklen_t peer_len = sizeof(peer);
  int conn = accept(fd, reinterpret_cast<struct sockaddr*>(&peer), &peer_len);
  if (conn < 0) {
    if (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR) {
      return JS_NULL;
    }
    return DevToolsThrowErrno(ctx, "accept");
  }
  if (!SetFdFlags(conn, true)) {
    int saved = errno;
    close(conn);
    return DevToolsThrowErrno(ctx, "accept: fcntl", saved);
  }
  int on = 1;
  setsockopt(conn, IPPROTO_TCP, TCP_NODELAY, &on, sizeof(on));
  return JS_NewInt32(ctx, conn);
}

// connectTcp(host, port) -> { fd, connected }（非阻塞发起，由事件循环等待连接就绪）
JSValue JsConnectTcp(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  const char* host = argc > 0 ? JS_ToCString(ctx, argv[0]) : nullptr;
  int32_t port = 0;
  if (host == nullptr || argc < 2 || JS_ToInt32(ctx, &port, argv[1]) < 0) {
    if (host != nullptr) {
      JS_FreeCString(ctx, host);
    }
    return JS_EXCEPTION;
  }
  struct addrinfo hints = {};
  hints.ai_family = AF_UNSPEC;
  hints.ai_socktype = SOCK_STREAM;
  char service[16];
  snprintf(service, sizeof(service), "%d", port);

  struct addrinfo* res = nullptr;
  int rc = getaddrinfo(host, service, &hints, &res);
  JS_FreeCString(ctx, host);
  if (rc != 0) {
    return JS_ThrowInternalError(ctx, "connectTcp: %s", gai_strerror(rc));
  }

  int fd = -1;
  bool connected = false;
  int saved = ECONNREFUSED;
  for (struct addrinfo* it = res; it != nullptr; it = it->ai_next) {
    fd = socket(it->ai_family, it->ai_socktype, it->ai_protocol);
    if (fd < 0) {
      saved = errno;
      continue;
    }
    if (!SetFdFlags(fd, true)) {
      saved = errno;
      close(fd);
      fd = -1;
      continue;
    }
    int on = 1;
    setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &on, sizeof(on));
    if (connect(fd, it->ai_addr, it->ai_addrlen) == 0) {
      connected = true;
      break;
    }
    if (errno == EINPROGRESS || errno == EWOULDBLOCK) {
      connected = false;
      break;
    }
    saved = errno;
    close(fd);
    fd = -1;
  }
  freeaddrinfo(res);
  if (fd < 0) {
    return DevToolsThrowErrno(ctx, "connectTcp", saved);
  }
  JSValue out = JS_NewObject(ctx);
  JS_SetPropertyStr(ctx, out, "fd", JS_NewInt32(ctx, fd));
  JS_SetPropertyStr(ctx, out, "connected", JS_NewBool(ctx, connected));
  return out;
}

// connectUnix(path) -> { fd, connected }（非阻塞发起）
JSValue JsConnectUnix(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  const char* path = argc > 0 ? JS_ToCString(ctx, argv[0]) : nullptr;
  if (path == nullptr) {
    return JS_ThrowTypeError(ctx, "connectUnix: path required");
  }
  struct sockaddr_un addr = {};
  addr.sun_family = AF_UNIX;
  if (strlen(path) >= sizeof(addr.sun_path)) {
    JS_FreeCString(ctx, path);
    return DevToolsThrowErrno(ctx, "connectUnix", ENAMETOOLONG);
  }
  strcpy(addr.sun_path, path);
  JS_FreeCString(ctx, path);

  int fd = socket(AF_UNIX, SOCK_STREAM, 0);
  if (fd < 0) {
    return DevToolsThrowErrno(ctx, "connectUnix: socket");
  }
  if (!SetFdFlags(fd, true)) {
    int saved = errno;
    close(fd);
    return DevToolsThrowErrno(ctx, "connectUnix: fcntl", saved);
  }
  bool connected = false;
  if (connect(fd, reinterpret_cast<struct sockaddr*>(&addr), sizeof(addr)) == 0) {
    connected = true;
  } else if (errno != EINPROGRESS && errno != EWOULDBLOCK) {
    int saved = errno;
    close(fd);
    return DevToolsThrowErrno(ctx, "connectUnix", saved);
  }
  JSValue out = JS_NewObject(ctx);
  JS_SetPropertyStr(ctx, out, "fd", JS_NewInt32(ctx, fd));
  JS_SetPropertyStr(ctx, out, "connected", JS_NewBool(ctx, connected));
  return out;
}

// socketError(fd) -> SO_ERROR
JSValue JsSocketError(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  int32_t fd = -1;
  if (argc < 1 || JS_ToInt32(ctx, &fd, argv[0]) < 0) {
    return JS_EXCEPTION;
  }
  int err = 0;
  socklen_t len = sizeof(err);
  if (getsockopt(fd, SOL_SOCKET, SO_ERROR, &err, &len) != 0) {
    return DevToolsThrowErrno(ctx, "socketError");
  }
  return JS_NewInt32(ctx, err);
}

// read(fd, maxBytes) -> Uint8Array（数据）| 空 Uint8Array（EOF）| null（EAGAIN）
JSValue JsRead(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  int32_t fd = -1;
  int32_t cap = 65536;
  if (argc < 1 || JS_ToInt32(ctx, &fd, argv[0]) < 0) {
    return JS_EXCEPTION;
  }
  if (argc > 1 && !JS_IsUndefined(argv[1]) && JS_ToInt32(ctx, &cap, argv[1]) < 0) {
    return JS_EXCEPTION;
  }
  if (cap <= 0) {
    cap = 65536;
  }
  std::vector<uint8_t> buf(static_cast<size_t>(cap));
  ssize_t n = 0;
  do {
    n = read(fd, buf.data(), buf.size());
  } while (n < 0 && errno == EINTR);
  if (n < 0) {
    if (errno == EAGAIN || errno == EWOULDBLOCK) {
      return JS_NULL;
    }
    return DevToolsThrowErrno(ctx, "read");
  }
  return JS_NewUint8ArrayCopy(ctx, buf.data(), static_cast<size_t>(n));
}

// write(fd, bytes) -> 已写字节数；EAGAIN 返回 -1，其余错误抛带 code/errno 的 Error
JSValue JsWrite(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  int32_t fd = -1;
  if (argc < 2 || JS_ToInt32(ctx, &fd, argv[0]) < 0) {
    return JS_EXCEPTION;
  }
  const uint8_t* data = nullptr;
  size_t len = 0;
  if (!DevToolsBytes(ctx, argv[1], &data, &len)) {
    return JS_EXCEPTION;
  }
  if (len == 0) {
    return JS_NewInt32(ctx, 0);
  }
  ssize_t n = 0;
  do {
    n = write(fd, data, len);
  } while (n < 0 && errno == EINTR);
  if (n < 0) {
    if (errno == EAGAIN || errno == EWOULDBLOCK) {
      return JS_NewInt32(ctx, -1);
    }
    return DevToolsThrowErrno(ctx, "write");
  }
  return JS_NewInt32(ctx, static_cast<int32_t>(n));
}

JSValue JsShutdownWrite(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  int32_t fd = -1;
  if (argc < 1 || JS_ToInt32(ctx, &fd, argv[0]) < 0) {
    return JS_EXCEPTION;
  }
  if (shutdown(fd, SHUT_WR) != 0 && errno != ENOTCONN && errno != EBADF) {
    return DevToolsThrowErrno(ctx, "shutdown");
  }
  return JS_UNDEFINED;
}

JSValue JsShutdownBoth(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  int32_t fd = -1;
  if (argc < 1 || JS_ToInt32(ctx, &fd, argv[0]) < 0) {
    return JS_EXCEPTION;
  }
  if (shutdown(fd, SHUT_RDWR) != 0 && errno != ENOTCONN && errno != EBADF) {
    return DevToolsThrowErrno(ctx, "shutdown");
  }
  return JS_UNDEFINED;
}

JSValue JsSetNonblock(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  int32_t fd = -1;
  if (argc < 1 || JS_ToInt32(ctx, &fd, argv[0]) < 0) {
    return JS_EXCEPTION;
  }
  bool enabled = argc < 2 || JS_ToBool(ctx, argv[1]) > 0;
  if (!SetFdFlags(fd, enabled)) {
    return DevToolsThrowErrno(ctx, "setNonblock");
  }
  return JS_UNDEFINED;
}

JSValue JsChmod(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  const char* path = argc > 0 ? JS_ToCString(ctx, argv[0]) : nullptr;
  int32_t mode = 0;
  if (path == nullptr || argc < 2 || JS_ToInt32(ctx, &mode, argv[1]) < 0) {
    if (path != nullptr) {
      JS_FreeCString(ctx, path);
    }
    return JS_EXCEPTION;
  }
  int rc = chmod(path, static_cast<mode_t>(mode));
  int saved = errno;
  JS_FreeCString(ctx, path);
  if (rc != 0) {
    return DevToolsThrowErrno(ctx, "chmod", saved);
  }
  return JS_UNDEFINED;
}

JSValue JsRandomBytes(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  int32_t count = 16;
  if (argc > 0 && JS_ToInt32(ctx, &count, argv[0]) < 0) {
    return JS_EXCEPTION;
  }
  if (count < 0 || count > 65536) {
    return JS_ThrowRangeError(ctx, "randomBytes: count out of range");
  }
  std::vector<uint8_t> raw(static_cast<size_t>(count));
  size_t filled = 0;
  while (filled < raw.size()) {
    size_t chunk = raw.size() - filled;
    if (chunk > 256) {
      chunk = 256;
    }
    if (getentropy(raw.data() + filled, chunk) != 0) {
      return DevToolsThrowErrno(ctx, "randomBytes");
    }
    filled += chunk;
  }
  return JS_NewUint8ArrayCopy(ctx, raw.data(), raw.size());
}

JSValue JsIsWindows(JSContext* ctx, JSValueConst, int, JSValueConst*) {
#if defined(__COSMOPOLITAN__)
  return JS_NewBool(ctx, IsWindows() != 0);
#else
  return JS_NewBool(ctx, false);
#endif
}

JSValue JsSetExitCode(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  int32_t code = 0;
  if (argc > 0 && JS_ToInt32(ctx, &code, argv[0]) < 0) {
    return JS_EXCEPTION;
  }
  g_exit_code.store(code, std::memory_order_release);
  return JS_UNDEFINED;
}

JSValue JsGetExitCode(JSContext* ctx, JSValueConst, int, JSValueConst*) {
  return JS_NewInt32(ctx, g_exit_code.load(std::memory_order_acquire));
}

struct SysExport {
  const char* name;
  JSCFunction* fn;
  int argc;
};

const SysExport kSysExports[] = {
    {"listenTcp", JsListenTcp, 3},
    {"listenUnix", JsListenUnix, 2},
    {"accept", JsAccept, 1},
    {"connectTcp", JsConnectTcp, 2},
    {"connectUnix", JsConnectUnix, 1},
    {"socketError", JsSocketError, 1},
    {"read", JsRead, 2},
    {"write", JsWrite, 2},
    {"shutdownWrite", JsShutdownWrite, 1},
    {"shutdownBoth", JsShutdownBoth, 1},
    {"setNonblock", JsSetNonblock, 2},
    {"chmod", JsChmod, 2},
    {"randomBytes", JsRandomBytes, 1},
    {"isWindows", JsIsWindows, 0},
    {"setExitCode", JsSetExitCode, 1},
    {"getExitCode", JsGetExitCode, 0},
};

int SysInit(JSContext* ctx, JSModuleDef* m) {
  for (const auto& entry : kSysExports) {
    JS_SetModuleExport(ctx, m, entry.name, JS_NewCFunction(ctx, entry.fn, entry.name, entry.argc));
  }
  return 0;
}

}  // namespace

extern "C" int devtools_get_exit_code(void) {
  return g_exit_code.load(std::memory_order_acquire);
}

extern "C" JSModuleDef* devtools_init_sys(JSContext* ctx, const char* module_name) {
  JSModuleDef* m = JS_NewCModule(ctx, module_name, SysInit);
  if (m == nullptr) {
    return nullptr;
  }
  for (const auto& entry : kSysExports) {
    JS_AddModuleExport(ctx, m, entry.name);
  }
  return m;
}
