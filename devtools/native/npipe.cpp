// devtools:npipe —— Windows 命名管道消息模式原语，暴露 NamedPipeServer 与 NamedPipeSocket 类。
// NT 重叠 I/O 无 POSIX poll 语义：后台线程接收连接与读字节，经非阻塞 wakeFd 唤醒 JS 事件循环。

#include <fcntl.h>
#include <unistd.h>

#include <algorithm>
#include <cstdint>
#include <deque>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "devtools_module.h"
#include "npipe_win_nt.h"

namespace {

using devtools::DevToolsBytes;
using devtools::DevToolsThrowErrno;

constexpr uint32_t kPipeBufferSize = 65536;

void SetNonblockCloexec(int fd) {
  int fd_flags = fcntl(fd, F_GETFD, 0);
  if (fd_flags >= 0) {
    fcntl(fd, F_SETFD, fd_flags | FD_CLOEXEC);
  }
  int fl = fcntl(fd, F_GETFL, 0);
  if (fl >= 0) {
    fcntl(fd, F_SETFL, fl | O_NONBLOCK);
  }
}

std::vector<uint16_t> Utf8ToUtf16Z(const std::string& input) {
  std::vector<uint16_t> out;
  out.reserve(input.size() + 1);
  size_t i = 0;
  while (i < input.size()) {
    uint32_t cp = 0;
    unsigned char c = static_cast<unsigned char>(input[i]);
    if (c < 0x80) {
      cp = c;
      i += 1;
    } else if ((c & 0xE0) == 0xC0 && i + 1 < input.size()) {
      cp = ((c & 0x1Fu) << 6) | (static_cast<unsigned char>(input[i + 1]) & 0x3Fu);
      i += 2;
    } else if ((c & 0xF0) == 0xE0 && i + 2 < input.size()) {
      cp = ((c & 0x0Fu) << 12) | ((static_cast<unsigned char>(input[i + 1]) & 0x3Fu) << 6) |
           (static_cast<unsigned char>(input[i + 2]) & 0x3Fu);
      i += 3;
    } else if ((c & 0xF8) == 0xF0 && i + 3 < input.size()) {
      cp = ((c & 0x07u) << 18) | ((static_cast<unsigned char>(input[i + 1]) & 0x3Fu) << 12) |
           ((static_cast<unsigned char>(input[i + 2]) & 0x3Fu) << 6) |
           (static_cast<unsigned char>(input[i + 3]) & 0x3Fu);
      i += 4;
    } else {
      cp = 0xFFFD;
      i += 1;
    }
    if (cp <= 0xFFFF) {
      out.push_back(static_cast<uint16_t>(cp));
    } else {
      cp -= 0x10000;
      out.push_back(static_cast<uint16_t>(0xD800 + (cp >> 10)));
      out.push_back(static_cast<uint16_t>(0xDC00 + (cp & 0x3FF)));
    }
  }
  out.push_back(0);
  return out;
}

// 共享唤醒管道：Server 关闭后活动连接仍可能执行 Wake()，用锁保护写端避免写已关闭 fd。
struct WakePipe {
  std::mutex mu;
  int read_fd = -1;
  int write_fd = -1;

  void Wake() {
    std::lock_guard<std::mutex> lk(mu);
    if (write_fd < 0) {
      return;
    }
    uint8_t one = 1;
    ssize_t ignored = write(write_fd, &one, 1);
    (void)ignored;
  }

  void Drain() {
    std::lock_guard<std::mutex> lk(mu);
    if (read_fd < 0) {
      return;
    }
    uint8_t buf[64];
    while (read(read_fd, buf, sizeof(buf)) > 0) {
    }
  }

  void Close() {
    std::lock_guard<std::mutex> lk(mu);
    if (write_fd >= 0) {
      close(write_fd);
      write_fd = -1;
    }
    if (read_fd >= 0) {
      close(read_fd);
      read_fd = -1;
    }
  }

  ~WakePipe() {
    Close();
  }
};

struct PipeConn {
  int64_t handle = -1;
  int64_t cancel_event = 0;
  std::shared_ptr<WakePipe> wake;
  std::mutex rx_mu;
  std::mutex write_mu;
  std::string rx;
  bool eof = false;
  bool closed = false;
  std::thread reader;

  void StartReader() {
    reader = std::thread([this]() { ReadLoop(); });
  }

  void ReadLoop() {
    std::vector<uint8_t> buf(kPipeBufferSize);
    int64_t event = devtools_nt_create_event_manual();
    if (event == 0) {
      MarkEof();
      return;
    }
    std::vector<uint8_t> ov(devtools_nt_overlapped_size(), 0);
    while (true) {
      {
        std::lock_guard<std::mutex> lk(rx_mu);
        if (closed) {
          break;
        }
      }
      uint32_t got = 0;
      int pending = 0;
      int is_eof = 0;
      int cancelled = 0;
      uint32_t err = 0;
      int ok = devtools_nt_read_file_async(handle, buf.data(), kPipeBufferSize, event, ov.data(),
                                           &got, &pending, &is_eof, &cancelled, &err);
      if (ok == 0) {
        break;
      }
      if (pending != 0) {
        uint32_t transferred = 0;
        int wait_eof = 0;
        int wait_cancelled = 0;
        uint32_t wait_err = 0;
        if (devtools_nt_wait_overlapped(handle, ov.data(), event, 0, cancel_event, &transferred,
                                        &wait_eof, &wait_cancelled, &wait_err) == 0) {
          break;
        }
        got = transferred;
        is_eof = wait_eof;
      }
      if (is_eof != 0 || got == 0) {
        break;
      }
      {
        std::lock_guard<std::mutex> lk(rx_mu);
        rx.append(reinterpret_cast<const char*>(buf.data()), got);
      }
      wake->Wake();
    }
    devtools_nt_close_handle(event);
    MarkEof();
  }

  void MarkEof() {
    {
      std::lock_guard<std::mutex> lk(rx_mu);
      eof = true;
    }
    if (wake) {
      wake->Wake();
    }
  }

  void Close() {
    {
      std::lock_guard<std::mutex> lk(rx_mu);
      if (closed) {
        return;
      }
      closed = true;
      eof = true;
    }
    if (cancel_event != 0) {
      devtools_nt_set_event(cancel_event);
    }
    if (handle >= 0) {
      devtools_nt_cancel_io(handle, nullptr);
    }
    if (reader.joinable()) {
      reader.join();
    }
    std::lock_guard<std::mutex> wlk(write_mu);
    if (handle >= 0) {
      devtools_nt_disconnect_and_close_pipe(handle);
      handle = -1;
    }
    if (cancel_event != 0) {
      devtools_nt_close_handle(cancel_event);
      cancel_event = 0;
    }
  }

  ~PipeConn() {
    Close();
  }
};

struct PipeServer {
  std::string path;
  int64_t stop_event = 0;
  int64_t pending_handle = -1;
  std::shared_ptr<WakePipe> wake;
  std::mutex mu;
  std::deque<std::unique_ptr<PipeConn>> accepted;
  bool closed = false;
  std::thread acceptor;

  int64_t CreateInstance(bool first) {
    auto wide = Utf8ToUtf16Z(path);
    uint32_t err = 0;
    return devtools_nt_create_named_pipe(wide.data(), first ? 1 : 0, kPipeBufferSize, &err);
  }

  void AcceptLoop() {
    bool first = false;
    while (true) {
      {
        std::lock_guard<std::mutex> lk(mu);
        if (closed) {
          return;
        }
      }
      int64_t handle = pending_handle;
      pending_handle = -1;
      if (handle < 0) {
        handle = CreateInstance(first);
        if (handle < 0) {
          return;
        }
      }
      int64_t event = devtools_nt_create_event_manual();
      if (event == 0) {
        devtools_nt_close_handle(handle);
        return;
      }
      std::vector<uint8_t> ov(devtools_nt_overlapped_size(), 0);
      uint32_t err = 0;
      int rc = devtools_nt_connect_named_pipe(handle, event, ov.data(), &err);
      if (rc < 0) {
        devtools_nt_close_handle(event);
        devtools_nt_close_handle(handle);
        return;
      }
      if (rc == 0) {
        uint32_t transferred = 0;
        int is_eof = 0;
        int is_cancelled = 0;
        uint32_t wait_err = 0;
        int ok = devtools_nt_wait_overlapped(handle, ov.data(), event, stop_event, 0, &transferred,
                                             &is_eof, &is_cancelled, &wait_err);
        devtools_nt_close_handle(event);
        if (ok == 0) {
          devtools_nt_close_handle(handle);
          return;
        }
      } else {
        devtools_nt_close_handle(event);
      }

      auto conn = std::make_unique<PipeConn>();
      conn->handle = handle;
      conn->cancel_event = devtools_nt_create_event_manual();
      conn->wake = wake;
      if (conn->cancel_event == 0) {
        devtools_nt_disconnect_and_close_pipe(handle);
        conn->handle = -1;
        continue;
      }
      conn->StartReader();
      {
        std::lock_guard<std::mutex> lk(mu);
        if (closed) {
          conn->Close();
          return;
        }
        accepted.push_back(std::move(conn));
      }
      wake->Wake();
      pending_handle = CreateInstance(false);
    }
  }

  void Close() {
    {
      std::lock_guard<std::mutex> lk(mu);
      if (closed) {
        return;
      }
      closed = true;
    }
    if (stop_event != 0) {
      devtools_nt_set_event(stop_event);
    }
    if (acceptor.joinable()) {
      acceptor.join();
    }
    if (pending_handle >= 0) {
      devtools_nt_close_handle(pending_handle);
      pending_handle = -1;
    }
    if (stop_event != 0) {
      devtools_nt_close_handle(stop_event);
      stop_event = 0;
    }
    accepted.clear();
    if (wake) {
      wake->Close();
    }
  }

  ~PipeServer() {
    Close();
  }
};

JSClassID g_server_class_id = 0;
JSClassID g_socket_class_id = 0;

void ServerFinalizer(JSRuntime*, JSValue val) {
  auto* srv = static_cast<PipeServer*>(JS_GetOpaque(val, g_server_class_id));
  if (srv != nullptr) {
    delete srv;
    JS_SetOpaque(val, nullptr);
  }
}

void SocketFinalizer(JSRuntime*, JSValue val) {
  auto* conn = static_cast<PipeConn*>(JS_GetOpaque(val, g_socket_class_id));
  if (conn != nullptr) {
    delete conn;
    JS_SetOpaque(val, nullptr);
  }
}

const JSClassDef kServerClassDef = {"NamedPipeServer", ServerFinalizer, nullptr, nullptr, nullptr};
const JSClassDef kSocketClassDef = {"NamedPipeSocket", SocketFinalizer, nullptr, nullptr, nullptr};

JSValue WrapSocket(JSContext* ctx, std::unique_ptr<PipeConn> conn) {
  JSValue obj = JS_NewObjectClass(ctx, g_socket_class_id);
  if (JS_IsException(obj)) {
    return JS_EXCEPTION;
  }
  JS_SetOpaque(obj, conn.release());
  return obj;
}

// new NamedPipeServer(path)
JSValue JsServerCtor(JSContext* ctx, JSValueConst new_target, int argc, JSValueConst* argv) {
  if (argc < 1) {
    return JS_ThrowTypeError(ctx, "NamedPipeServer: path required");
  }
  const char* path = JS_ToCString(ctx, argv[0]);
  if (path == nullptr) {
    return JS_EXCEPTION;
  }
  if (devtools_nt_is_windows() == 0) {
    JS_FreeCString(ctx, path);
    return DevToolsThrowErrno(ctx, "NamedPipeServer", ENOSYS);
  }
  int fds[2] = {-1, -1};
  if (pipe(fds) != 0) {
    int saved = errno;
    JS_FreeCString(ctx, path);
    return DevToolsThrowErrno(ctx, "NamedPipeServer: pipe", saved);
  }
  SetNonblockCloexec(fds[0]);
  SetNonblockCloexec(fds[1]);

  auto srv = std::make_unique<PipeServer>();
  srv->path = path;
  JS_FreeCString(ctx, path);
  srv->wake = std::make_shared<WakePipe>();
  srv->wake->read_fd = fds[0];
  srv->wake->write_fd = fds[1];
  srv->stop_event = devtools_nt_create_event_manual();
  if (srv->stop_event == 0) {
    return JS_ThrowInternalError(ctx, "NamedPipeServer: CreateEvent failed");
  }
  srv->pending_handle = srv->CreateInstance(true);
  if (srv->pending_handle < 0) {
    return JS_ThrowInternalError(ctx, "NamedPipeServer: CreateNamedPipe failed");
  }

  JSValue proto = JS_GetPropertyStr(ctx, new_target, "prototype");
  if (JS_IsException(proto)) {
    return JS_EXCEPTION;
  }
  JSValue obj = JS_NewObjectProtoClass(ctx, proto, g_server_class_id);
  JS_FreeValue(ctx, proto);
  if (JS_IsException(obj)) {
    return JS_EXCEPTION;
  }
  PipeServer* raw = srv.release();
  raw->acceptor = std::thread([raw]() { raw->AcceptLoop(); });
  JS_SetOpaque(obj, raw);
  return obj;
}

JSValue JsServerWakeFd(JSContext* ctx, JSValueConst this_val) {
  auto* srv = static_cast<PipeServer*>(JS_GetOpaque2(ctx, this_val, g_server_class_id));
  if (srv == nullptr || !srv->wake) {
    return JS_NewInt32(ctx, -1);
  }
  std::lock_guard<std::mutex> lk(srv->wake->mu);
  return JS_NewInt32(ctx, srv->wake->read_fd);
}

JSValue JsServerTakeAccepted(JSContext* ctx, JSValueConst this_val, int, JSValueConst*) {
  auto* srv = static_cast<PipeServer*>(JS_GetOpaque2(ctx, this_val, g_server_class_id));
  if (srv == nullptr) {
    return JS_EXCEPTION;
  }
  std::deque<std::unique_ptr<PipeConn>> taken;
  {
    std::lock_guard<std::mutex> lk(srv->mu);
    taken.swap(srv->accepted);
  }
  JSValue array = JS_NewArray(ctx);
  uint32_t idx = 0;
  while (!taken.empty()) {
    JSValue sock = WrapSocket(ctx, std::move(taken.front()));
    taken.pop_front();
    JS_SetPropertyUint32(ctx, array, idx++, sock);
  }
  return array;
}

JSValue JsServerDrainWake(JSContext* ctx, JSValueConst this_val, int, JSValueConst*) {
  auto* srv = static_cast<PipeServer*>(JS_GetOpaque2(ctx, this_val, g_server_class_id));
  if (srv != nullptr && srv->wake) {
    srv->wake->Drain();
  }
  return JS_UNDEFINED;
}

JSValue JsServerClose(JSContext* ctx, JSValueConst this_val, int, JSValueConst*) {
  auto* srv = static_cast<PipeServer*>(JS_GetOpaque2(ctx, this_val, g_server_class_id));
  if (srv != nullptr) {
    srv->Close();
  }
  return JS_UNDEFINED;
}

JSValue JsSocketRead(JSContext* ctx, JSValueConst this_val, int argc, JSValueConst* argv) {
  auto* conn = static_cast<PipeConn*>(JS_GetOpaque2(ctx, this_val, g_socket_class_id));
  if (conn == nullptr) {
    return JS_EXCEPTION;
  }
  int32_t cap = static_cast<int32_t>(kPipeBufferSize);
  if (argc > 0 && !JS_IsUndefined(argv[0]) && JS_ToInt32(ctx, &cap, argv[0]) < 0) {
    return JS_EXCEPTION;
  }
  if (cap <= 0) {
    cap = static_cast<int32_t>(kPipeBufferSize);
  }
  std::lock_guard<std::mutex> lk(conn->rx_mu);
  if (conn->rx.empty()) {
    return conn->eof ? JS_NewUint8ArrayCopy(ctx, nullptr, 0) : JS_NULL;
  }
  size_t n = std::min<size_t>(conn->rx.size(), static_cast<size_t>(cap));
  JSValue out = JS_NewUint8ArrayCopy(ctx, reinterpret_cast<const uint8_t*>(conn->rx.data()), n);
  conn->rx.erase(0, n);
  return out;
}

JSValue JsSocketWrite(JSContext* ctx, JSValueConst this_val, int argc, JSValueConst* argv) {
  auto* conn = static_cast<PipeConn*>(JS_GetOpaque2(ctx, this_val, g_socket_class_id));
  if (conn == nullptr || argc < 1) {
    return JS_EXCEPTION;
  }
  const uint8_t* data = nullptr;
  size_t len = 0;
  if (!DevToolsBytes(ctx, argv[0], &data, &len)) {
    return JS_EXCEPTION;
  }
  std::lock_guard<std::mutex> lk(conn->write_mu);
  if (conn->handle < 0) {
    return DevToolsThrowErrno(ctx, "npipe.write", EPIPE);
  }
  size_t written = 0;
  std::vector<uint8_t> ov(devtools_nt_overlapped_size(), 0);
  while (written < len) {
    int64_t event = devtools_nt_create_event_manual();
    if (event == 0) {
      return JS_ThrowInternalError(ctx, "npipe.write: CreateEvent failed");
    }
    uint32_t chunk = static_cast<uint32_t>(std::min<size_t>(len - written, kPipeBufferSize));
    uint32_t n = 0;
    int pending = 0;
    uint32_t err = 0;
    int ok = devtools_nt_write_file_async(conn->handle, data + written, chunk, event, ov.data(), &n,
                                          &pending, &err);
    if (ok == 0) {
      devtools_nt_close_handle(event);
      return JS_ThrowInternalError(ctx, "npipe.write: WriteFile failed: %u", err);
    }
    if (pending != 0) {
      uint32_t transferred = 0;
      int is_eof = 0;
      int is_cancelled = 0;
      uint32_t wait_err = 0;
      if (devtools_nt_wait_overlapped(conn->handle, ov.data(), event, 0, conn->cancel_event,
                                      &transferred, &is_eof, &is_cancelled, &wait_err) == 0) {
        devtools_nt_close_handle(event);
        return JS_ThrowInternalError(ctx, "npipe.write: WriteFile wait failed: %u", wait_err);
      }
      n = transferred;
    }
    devtools_nt_close_handle(event);
    written += n;
  }
  return JS_UNDEFINED;
}

JSValue JsSocketEof(JSContext* ctx, JSValueConst this_val, int, JSValueConst*) {
  auto* conn = static_cast<PipeConn*>(JS_GetOpaque2(ctx, this_val, g_socket_class_id));
  if (conn == nullptr) {
    return JS_NewBool(ctx, true);
  }
  std::lock_guard<std::mutex> lk(conn->rx_mu);
  return JS_NewBool(ctx, conn->eof && conn->rx.empty());
}

JSValue JsSocketShutdownWrite(JSContext* ctx, JSValueConst this_val, int, JSValueConst*) {
  auto* conn = static_cast<PipeConn*>(JS_GetOpaque2(ctx, this_val, g_socket_class_id));
  if (conn == nullptr) {
    return JS_UNDEFINED;
  }
  std::lock_guard<std::mutex> lk(conn->write_mu);
  if (conn->handle < 0) {
    return JS_UNDEFINED;
  }
  int64_t event = devtools_nt_create_event_manual();
  if (event == 0) {
    return JS_UNDEFINED;
  }
  std::vector<uint8_t> ov(devtools_nt_overlapped_size(), 0);
  uint32_t n = 0;
  int pending = 0;
  uint32_t err = 0;
  // 消息模式命名管道以 0 字节消息表示写方向半关闭（与 go-winio 协议一致）。
  int ok = devtools_nt_write_file_async(conn->handle, "", 0, event, ov.data(), &n, &pending, &err);
  if (ok != 0 && pending != 0) {
    uint32_t transferred = 0;
    int is_eof = 0;
    int is_cancelled = 0;
    uint32_t wait_err = 0;
    devtools_nt_wait_overlapped(conn->handle, ov.data(), event, 0, conn->cancel_event, &transferred,
                                &is_eof, &is_cancelled, &wait_err);
  }
  devtools_nt_close_handle(event);
  return JS_UNDEFINED;
}

JSValue JsSocketClose(JSContext* ctx, JSValueConst this_val, int, JSValueConst*) {
  auto* conn = static_cast<PipeConn*>(JS_GetOpaque2(ctx, this_val, g_socket_class_id));
  if (conn != nullptr) {
    conn->Close();
  }
  return JS_UNDEFINED;
}

const JSCFunctionListEntry kServerProtoFuncs[] = {
    JS_CGETSET_DEF("wakeFd", JsServerWakeFd, nullptr),
    JS_CFUNC_DEF("takeAccepted", 0, JsServerTakeAccepted),
    JS_CFUNC_DEF("drainWake", 0, JsServerDrainWake),
    JS_CFUNC_DEF("close", 0, JsServerClose),
};

const JSCFunctionListEntry kSocketProtoFuncs[] = {
    JS_CFUNC_DEF("read", 1, JsSocketRead),
    JS_CFUNC_DEF("write", 1, JsSocketWrite),
    JS_CFUNC_DEF("eof", 0, JsSocketEof),
    JS_CFUNC_DEF("shutdownWrite", 0, JsSocketShutdownWrite),
    JS_CFUNC_DEF("close", 0, JsSocketClose),
};

int NpipeInit(JSContext* ctx, JSModuleDef* m) {
  JSRuntime* rt = JS_GetRuntime(ctx);
  if (g_server_class_id == 0) {
    JS_NewClassID(rt, &g_server_class_id);
  }
  if (!JS_IsRegisteredClass(rt, g_server_class_id)) {
    JS_NewClass(rt, g_server_class_id, &kServerClassDef);
  }
  if (g_socket_class_id == 0) {
    JS_NewClassID(rt, &g_socket_class_id);
  }
  if (!JS_IsRegisteredClass(rt, g_socket_class_id)) {
    JS_NewClass(rt, g_socket_class_id, &kSocketClassDef);
  }

  JSValue sock_proto = JS_NewObject(ctx);
  JS_SetPropertyFunctionList(
      ctx, sock_proto, kSocketProtoFuncs,
      static_cast<int>(sizeof(kSocketProtoFuncs) / sizeof(kSocketProtoFuncs[0])));
  JS_SetClassProto(ctx, g_socket_class_id, sock_proto);

  JSValue srv_proto = JS_NewObject(ctx);
  JS_SetPropertyFunctionList(
      ctx, srv_proto, kServerProtoFuncs,
      static_cast<int>(sizeof(kServerProtoFuncs) / sizeof(kServerProtoFuncs[0])));
  JS_SetClassProto(ctx, g_server_class_id, srv_proto);

  JSValue srv_ctor =
      JS_NewCFunction2(ctx, JsServerCtor, "NamedPipeServer", 1, JS_CFUNC_constructor, 0);
  JS_SetConstructor(ctx, srv_ctor, srv_proto);
  JS_SetModuleExport(ctx, m, "NamedPipeServer", srv_ctor);
  return 0;
}

}  // namespace

extern "C" JSModuleDef* devtools_init_npipe(JSContext* ctx, const char* module_name) {
  JSModuleDef* m = JS_NewCModule(ctx, module_name, NpipeInit);
  if (m == nullptr) {
    return nullptr;
  }
  JS_AddModuleExport(ctx, m, "NamedPipeServer");
  return m;
}
