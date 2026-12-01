// rose:sys —— 宿主进程与 socket 的最小原语。
//
// 这里只提供"系统调用形状"的能力：建连、监听、非阻塞读写、文件读写、时钟与随机数。
// 协议、事件循环、重试策略全部留在 TypeScript，模块不持有业务状态。

#include <fcntl.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>

#include <cmath>
#include <cstdlib>
#include <string>
#include <vector>

#include "rose_module.h"

#if defined(__COSMOPOLITAN__)
#include <cosmo.h>
#endif

namespace {

using rose::RoseBytes;
using rose::RoseDeclareExport;
using rose::RoseSetExport;
using rose::RoseSetFunction;
using rose::RoseThrowErrno;

int64_t SocketOf(JSContext* ctx, JSValueConst value) {
  int64_t fd = -1;
  if (JS_ToInt64(ctx, &fd, value) < 0) {
    return -1;
  }
  return fd;
}

// 非阻塞 connect + poll，超时返回 ETIMEDOUT；成功后保持非阻塞以便 read 返回 EAGAIN。
int ConnectWithTimeout(int fd, const sockaddr* addr, socklen_t len, int timeout_ms) {
  int flags = fcntl(fd, F_GETFL, 0);
  if (flags < 0 || fcntl(fd, F_SETFL, flags | O_NONBLOCK) < 0) {
    return -1;
  }
  if (connect(fd, addr, len) == 0) {
    return 0;
  }
  if (errno != EINPROGRESS && errno != EWOULDBLOCK) {
    return -1;
  }
  struct pollfd pfd = {fd, POLLOUT, 0};
  int ready = 0;
  do {
    ready = poll(&pfd, 1, timeout_ms);
  } while (ready < 0 && errno == EINTR);
  if (ready == 0) {
    errno = ETIMEDOUT;
    return -1;
  }
  if (ready < 0) {
    return -1;
  }
  int err = 0;
  socklen_t err_len = sizeof(err);
  if (getsockopt(fd, SOL_SOCKET, SO_ERROR, &err, &err_len) < 0) {
    return -1;
  }
  if (err != 0) {
    errno = err;
    return -1;
  }
  return 0;
}

JSValue MakeStreamSocket(JSContext* ctx, int fd) {
  return JS_NewInt32(ctx, fd);
}

// listenTcp(host, port, backlog) -> { fd, port }
JSValue JsListenTcp(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  (void)argc;
  const char* host = argc > 0 && JS_IsString(argv[0]) ? JS_ToCString(ctx, argv[0]) : nullptr;
  int32_t port = 0;
  int32_t backlog = 128;
  if (argc > 1 && JS_ToInt32(ctx, &port, argv[1]) < 0) {
    if (host != nullptr)
      JS_FreeCString(ctx, host);
    return JS_EXCEPTION;
  }
  if (argc > 2) {
    JS_ToInt32(ctx, &backlog, argv[2]);
  }
  struct addrinfo hints = {};
  hints.ai_family = AF_UNSPEC;
  hints.ai_socktype = SOCK_STREAM;
  hints.ai_flags = AI_PASSIVE;
  char service[16];
  snprintf(service, sizeof(service), "%d", port);
  struct addrinfo* res = nullptr;
  int rc = getaddrinfo(host, service, &hints, &res);
  if (host != nullptr)
    JS_FreeCString(ctx, host);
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
    if (bind(fd, it->ai_addr, it->ai_addrlen) == 0 && listen(fd, backlog) == 0) {
      break;
    }
    saved = errno;
    close(fd);
    fd = -1;
  }
  freeaddrinfo(res);
  if (fd < 0) {
    return RoseThrowErrno(ctx, "listenTcp", saved);
  }
  struct sockaddr_storage bound = {};
  socklen_t bound_len = sizeof(bound);
  int bound_port = port;
  if (getsockname(fd, reinterpret_cast<struct sockaddr*>(&bound), &bound_len) == 0) {
    if (bound.ss_family == AF_INET) {
      bound_port = ntohs(reinterpret_cast<struct sockaddr_in*>(&bound)->sin_port);
    } else if (bound.ss_family == AF_INET6) {
      bound_port = ntohs(reinterpret_cast<struct sockaddr_in6*>(&bound)->sin6_port);
    }
  }
  fcntl(fd, F_SETFL, fcntl(fd, F_GETFL, 0) | O_NONBLOCK);
  JSValue out = JS_NewObject(ctx);
  JS_SetPropertyStr(ctx, out, "fd", JS_NewInt32(ctx, fd));
  JS_SetPropertyStr(ctx, out, "port", JS_NewInt32(ctx, bound_port));
  return out;
}

// listenUnix(path, backlog) -> fd
JSValue JsListenUnix(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  (void)argc;
  const char* path = argc > 0 ? JS_ToCString(ctx, argv[0]) : nullptr;
  if (path == nullptr) {
    return JS_ThrowTypeError(ctx, "listenUnix: path required");
  }
  int32_t backlog = 128;
  if (argc > 1) {
    JS_ToInt32(ctx, &backlog, argv[1]);
  }
  struct sockaddr_un addr = {};
  addr.sun_family = AF_UNIX;
  if (strlen(path) >= sizeof(addr.sun_path)) {
    JS_FreeCString(ctx, path);
    return JS_ThrowRangeError(ctx, "listenUnix: path too long");
  }
  strcpy(addr.sun_path, path);
  int fd = socket(AF_UNIX, SOCK_STREAM, 0);
  if (fd < 0) {
    JS_FreeCString(ctx, path);
    return RoseThrowErrno(ctx, "listenUnix: socket");
  }
  unlink(path);
  if (bind(fd, reinterpret_cast<struct sockaddr*>(&addr), sizeof(addr)) != 0 ||
      listen(fd, backlog) != 0) {
    int saved = errno;
    close(fd);
    JS_FreeCString(ctx, path);
    return RoseThrowErrno(ctx, "listenUnix: bind", saved);
  }
  JS_FreeCString(ctx, path);
  fcntl(fd, F_SETFL, fcntl(fd, F_GETFL, 0) | O_NONBLOCK);
  return MakeStreamSocket(ctx, fd);
}

// accept(fd) -> fd | null（null 表示此刻没有待接入连接）
JSValue JsAccept(JSContext* ctx, JSValueConst, int, JSValueConst* argv) {
  int64_t fd = SocketOf(ctx, argv[0]);
  if (fd < 0) {
    return JS_EXCEPTION;
  }
  struct sockaddr_storage peer = {};
  socklen_t peer_len = sizeof(peer);
  int conn = accept(static_cast<int>(fd), reinterpret_cast<struct sockaddr*>(&peer), &peer_len);
  if (conn < 0) {
    if (errno == EAGAIN || errno == EWOULDBLOCK || errno == EINTR) {
      return JS_NULL;
    }
    return RoseThrowErrno(ctx, "accept");
  }
  fcntl(conn, F_SETFL, fcntl(conn, F_GETFL, 0) | O_NONBLOCK);
  int on = 1;
  setsockopt(conn, IPPROTO_TCP, TCP_NODELAY, &on, sizeof(on));
  return JS_NewInt32(ctx, conn);
}

// connectTcp(host, port, timeoutMs) -> fd
JSValue JsConnectTcp(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  (void)argc;
  const char* host = argc > 0 ? JS_ToCString(ctx, argv[0]) : nullptr;
  int32_t port = 0;
  int32_t timeout_ms = 5000;
  if (host == nullptr || JS_ToInt32(ctx, &port, argv[1]) < 0) {
    if (host != nullptr)
      JS_FreeCString(ctx, host);
    return JS_EXCEPTION;
  }
  if (argc > 2) {
    JS_ToInt32(ctx, &timeout_ms, argv[2]);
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
  int saved = ECONNREFUSED;
  for (struct addrinfo* it = res; it != nullptr; it = it->ai_next) {
    fd = socket(it->ai_family, it->ai_socktype, it->ai_protocol);
    if (fd < 0) {
      saved = errno;
      continue;
    }
    if (ConnectWithTimeout(fd, it->ai_addr, it->ai_addrlen, timeout_ms) == 0) {
      break;
    }
    saved = errno;
    close(fd);
    fd = -1;
  }
  freeaddrinfo(res);
  if (fd < 0) {
    return RoseThrowErrno(ctx, "connectTcp", saved);
  }
  int on = 1;
  setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &on, sizeof(on));
  return JS_NewInt32(ctx, fd);
}

// connectUnix(path, timeoutMs) -> fd
JSValue JsConnectUnix(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  (void)argc;
  const char* path = argc > 0 ? JS_ToCString(ctx, argv[0]) : nullptr;
  if (path == nullptr) {
    return JS_ThrowTypeError(ctx, "connectUnix: path required");
  }
  int32_t timeout_ms = 5000;
  if (argc > 1) {
    JS_ToInt32(ctx, &timeout_ms, argv[1]);
  }
  struct sockaddr_un addr = {};
  addr.sun_family = AF_UNIX;
  if (strlen(path) >= sizeof(addr.sun_path)) {
    JS_FreeCString(ctx, path);
    return JS_ThrowRangeError(ctx, "connectUnix: path too long");
  }
  strcpy(addr.sun_path, path);
  JS_FreeCString(ctx, path);
  int fd = socket(AF_UNIX, SOCK_STREAM, 0);
  if (fd < 0) {
    return RoseThrowErrno(ctx, "connectUnix: socket");
  }
  if (ConnectWithTimeout(fd, reinterpret_cast<struct sockaddr*>(&addr), sizeof(addr), timeout_ms) !=
      0) {
    int saved = errno;
    close(fd);
    return RoseThrowErrno(ctx, "connectUnix", saved);
  }
  return JS_NewInt32(ctx, fd);
}

// read(fd, maxBytes) -> ArrayBuffer（数据）| 空 ArrayBuffer（EOF）| null（EAGAIN）
JSValue JsRead(JSContext* ctx, JSValueConst, int, JSValueConst* argv) {
  int64_t fd = SocketOf(ctx, argv[0]);
  int32_t cap = 0;
  if (fd < 0 || JS_ToInt32(ctx, &cap, argv[1]) < 0) {
    return JS_EXCEPTION;
  }
  if (cap <= 0) {
    cap = 65536;
  }
  std::vector<uint8_t> buf(static_cast<size_t>(cap));
  ssize_t n = 0;
  do {
    n = read(static_cast<int>(fd), buf.data(), buf.size());
  } while (n < 0 && errno == EINTR);
  if (n < 0) {
    if (errno == EAGAIN || errno == EWOULDBLOCK) {
      return JS_NULL;
    }
    return RoseThrowErrno(ctx, "read");
  }
  return JS_NewArrayBufferCopy(ctx, buf.data(), static_cast<size_t>(n));
}

// write(fd, bytes) -> 已写字节数；EAGAIN 返回 -1（其余错误抛异常）
JSValue JsWrite(JSContext* ctx, JSValueConst, int, JSValueConst* argv) {
  int64_t fd = SocketOf(ctx, argv[0]);
  if (fd < 0) {
    return JS_EXCEPTION;
  }
  const uint8_t* data = nullptr;
  size_t len = 0;
  if (!RoseBytes(ctx, argv[1], &data, &len)) {
    return JS_EXCEPTION;
  }
  ssize_t n = 0;
  do {
    n = write(static_cast<int>(fd), data, len);
  } while (n < 0 && errno == EINTR);
  if (n < 0) {
    if (errno == EAGAIN || errno == EWOULDBLOCK) {
      return JS_NewInt32(ctx, -1);
    }
    return RoseThrowErrno(ctx, "write");
  }
  return JS_NewInt32(ctx, static_cast<int32_t>(n));
}

JSValue JsClose(JSContext* ctx, JSValueConst, int, JSValueConst* argv) {
  int64_t fd = SocketOf(ctx, argv[0]);
  if (fd < 0) {
    return JS_EXCEPTION;
  }
  if (close(static_cast<int>(fd)) != 0 && errno != EBADF) {
    return RoseThrowErrno(ctx, "close");
  }
  return JS_UNDEFINED;
}

JSValue JsShutdownWrite(JSContext* ctx, JSValueConst, int, JSValueConst* argv) {
  int64_t fd = SocketOf(ctx, argv[0]);
  if (fd < 0) {
    return JS_EXCEPTION;
  }
  if (shutdown(static_cast<int>(fd), SHUT_WR) != 0 && errno != ENOTCONN) {
    return RoseThrowErrno(ctx, "shutdown");
  }
  return JS_UNDEFINED;
}

JSValue JsSetNonblock(JSContext* ctx, JSValueConst, int, JSValueConst* argv) {
  int64_t fd = SocketOf(ctx, argv[0]);
  if (fd < 0) {
    return JS_EXCEPTION;
  }
  int flags = fcntl(static_cast<int>(fd), F_GETFL, 0);
  if (flags < 0 || fcntl(static_cast<int>(fd), F_SETFL, flags | O_NONBLOCK) < 0) {
    return RoseThrowErrno(ctx, "setNonblock");
  }
  return JS_UNDEFINED;
}

// socketErrno(fd) -> SO_ERROR
JSValue JsSocketErrno(JSContext* ctx, JSValueConst, int, JSValueConst* argv) {
  int64_t fd = SocketOf(ctx, argv[0]);
  if (fd < 0) {
    return JS_EXCEPTION;
  }
  int err = 0;
  socklen_t len = sizeof(err);
  if (getsockopt(static_cast<int>(fd), SOL_SOCKET, SO_ERROR, &err, &len) != 0) {
    return RoseThrowErrno(ctx, "socketErrno");
  }
  return JS_NewInt32(ctx, err);
}

// now() -> 单调时钟秒数（浮点）
JSValue JsNow(JSContext* ctx, JSValueConst, int, JSValueConst*) {
  struct timespec ts = {};
  clock_gettime(CLOCK_MONOTONIC, &ts);
  return JS_NewFloat64(ctx, static_cast<double>(ts.tv_sec) + static_cast<double>(ts.tv_nsec) / 1e9);
}

// randomHex(bytes) -> 小写十六进制
JSValue JsRandomHex(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  (void)argc;
  int32_t count = 16;
  if (argc > 0) {
    JS_ToInt32(ctx, &count, argv[0]);
  }
  if (count <= 0 || count > 256) {
    return JS_ThrowRangeError(ctx, "randomHex: bytes out of range");
  }
  std::vector<uint8_t> raw(static_cast<size_t>(count));
  if (getentropy(raw.data(), raw.size()) != 0) {
    return RoseThrowErrno(ctx, "randomHex");
  }
  static const char kHex[] = "0123456789abcdef";
  std::string out;
  out.reserve(raw.size() * 2);
  for (uint8_t byte : raw) {
    out.push_back(kHex[byte >> 4]);
    out.push_back(kHex[byte & 0x0f]);
  }
  return JS_NewStringLen(ctx, out.data(), out.size());
}

JSValue JsErrnoString(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  (void)argc;
  int32_t err = 0;
  if (argc > 0) {
    JS_ToInt32(ctx, &err, argv[0]);
  }
  return JS_NewString(ctx, strerror(err));
}

JSValue JsUnlink(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  (void)argc;
  const char* path = argc > 0 ? JS_ToCString(ctx, argv[0]) : nullptr;
  if (path == nullptr) {
    return JS_ThrowTypeError(ctx, "unlink: path required");
  }
  int rc = unlink(path);
  int saved = errno;
  JS_FreeCString(ctx, path);
  if (rc != 0 && saved != ENOENT) {
    return RoseThrowErrno(ctx, "unlink", saved);
  }
  return JS_UNDEFINED;
}

// readFile(path) -> ArrayBuffer
JSValue JsReadFile(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  (void)argc;
  const char* path = argc > 0 ? JS_ToCString(ctx, argv[0]) : nullptr;
  if (path == nullptr) {
    return JS_ThrowTypeError(ctx, "readFile: path required");
  }
  int fd = open(path, O_RDONLY);
  if (fd < 0) {
    int saved = errno;
    JS_FreeCString(ctx, path);
    return RoseThrowErrno(ctx, "readFile: open", saved);
  }
  std::string data;
  uint8_t chunk[65536];
  while (true) {
    ssize_t n = read(fd, chunk, sizeof(chunk));
    if (n < 0) {
      if (errno == EINTR) {
        continue;
      }
      int saved = errno;
      close(fd);
      JS_FreeCString(ctx, path);
      return RoseThrowErrno(ctx, "readFile: read", saved);
    }
    if (n == 0) {
      break;
    }
    data.append(reinterpret_cast<const char*>(chunk), static_cast<size_t>(n));
  }
  close(fd);
  JS_FreeCString(ctx, path);
  return JS_NewArrayBufferCopy(ctx, reinterpret_cast<const uint8_t*>(data.data()), data.size());
}

// writeFile(path, bytes, exclusive) -> void
JSValue JsWriteFile(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  (void)argc;
  const char* path = argc > 0 ? JS_ToCString(ctx, argv[0]) : nullptr;
  if (path == nullptr) {
    return JS_ThrowTypeError(ctx, "writeFile: path required");
  }
  const uint8_t* data = nullptr;
  size_t len = 0;
  if (argc < 2 || !RoseBytes(ctx, argv[1], &data, &len)) {
    JS_FreeCString(ctx, path);
    return JS_EXCEPTION;
  }
  bool exclusive = false;
  if (argc > 2) {
    exclusive = JS_ToBool(ctx, argv[2]) > 0;
  }
  int flags = O_WRONLY | O_CREAT | (exclusive ? O_EXCL : O_TRUNC);
  int fd = open(path, flags, 0644);
  if (fd < 0) {
    int saved = errno;
    JS_FreeCString(ctx, path);
    return RoseThrowErrno(ctx, "", saved);
  }
  size_t written = 0;
  while (written < len) {
    ssize_t n = write(fd, data + written, len - written);
    if (n < 0) {
      if (errno == EINTR) {
        continue;
      }
      int saved = errno;
      close(fd);
      JS_FreeCString(ctx, path);
      return RoseThrowErrno(ctx, "", saved);
    }
    written += static_cast<size_t>(n);
  }
  close(fd);
  JS_FreeCString(ctx, path);
  return JS_UNDEFINED;
}

// fileSize(path) -> number（不存在返回 -1）
JSValue JsFileSize(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  (void)argc;
  const char* path = argc > 0 ? JS_ToCString(ctx, argv[0]) : nullptr;
  if (path == nullptr) {
    return JS_ThrowTypeError(ctx, "fileSize: path required");
  }
  struct stat st = {};
  int rc = stat(path, &st);
  int saved = errno;
  JS_FreeCString(ctx, path);
  if (rc != 0) {
    if (saved == ENOENT) {
      return JS_NewInt64(ctx, -1);
    }
    return RoseThrowErrno(ctx, "fileSize", saved);
  }
  return JS_NewInt64(ctx, static_cast<int64_t>(st.st_size));
}

JSValue JsIsWindows(JSContext* ctx, JSValueConst, int, JSValueConst*) {
#if defined(__COSMOPOLITAN__)
  return JS_NewBool(ctx, IsWindows() != 0);
#else
  return JS_NewBool(ctx, false);
#endif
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
    {"connectTcp", JsConnectTcp, 3},
    {"connectUnix", JsConnectUnix, 2},
    {"read", JsRead, 2},
    {"write", JsWrite, 2},
    {"close", JsClose, 1},
    {"shutdownWrite", JsShutdownWrite, 1},
    {"setNonblock", JsSetNonblock, 1},
    {"socketErrno", JsSocketErrno, 1},
    {"now", JsNow, 0},
    {"randomHex", JsRandomHex, 1},
    {"errnoString", JsErrnoString, 1},
    {"unlink", JsUnlink, 1},
    {"readFile", JsReadFile, 1},
    {"writeFile", JsWriteFile, 3},
    {"fileSize", JsFileSize, 1},
    {"isWindows", JsIsWindows, 0},
};

int SysInit(JSContext* ctx, JSModuleDef* m) {
  for (const auto& entry : kSysExports) {
    JS_SetModuleExport(ctx, m, entry.name, JS_NewCFunction(ctx, entry.fn, entry.name, entry.argc));
  }
  return 0;
}

}  // namespace

extern "C" JSModuleDef* rose_init_sys(JSContext* ctx, const char* module_name) {
  JSModuleDef* m = JS_NewCModule(ctx, module_name, SysInit);
  if (m == nullptr) {
    return nullptr;
  }
  for (const auto& entry : kSysExports) {
    JS_AddModuleExport(ctx, m, entry.name);
  }
  return m;
}
