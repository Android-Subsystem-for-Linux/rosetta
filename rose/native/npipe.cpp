// rose:npipe —— Windows 命名管道监听器，给 JS 事件循环用的 fd 形状适配层。
//
// NT 的命名管道没有 poll 语义，只能重叠 I/O + 事件等待。这里用两个后台线程
// （接受连接、逐连接读取）把结果放进缓冲区，再用一根唤醒管道通知 JS 侧。
// 写入在调用线程里同步完成，避免第三类线程。

#include <unistd.h>

#include <algorithm>
#include <cstdint>
#include <deque>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <unordered_map>
#include <vector>

#include "npipe_win_nt.h"
#include "rose_module.h"

namespace {

using rose::RoseBytes;
using rose::RoseThrowErrno;

constexpr uint32_t kPipeBufferSize = 65536;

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

struct PipeConn {
  int64_t handle = -1;
  std::mutex mu;
  std::string rx;
  bool eof = false;
  bool closed = false;
  std::thread reader;
};

struct PipeListener {
  std::string path;
  int64_t stop_event = 0;
  int64_t pending_handle = -1;
  int wake_write = -1;
  std::mutex mu;
  std::deque<int64_t> accepted;
  bool closed = false;
  std::thread acceptor;
};

struct NpipeState {
  std::mutex mu;
  std::unordered_map<int64_t, std::unique_ptr<PipeConn>> conns;
  std::unique_ptr<PipeListener> listener;
  int64_t next_id = 1;
};

NpipeState& State() {
  static NpipeState state;
  return state;
}

int64_t CreatePipeInstance(PipeListener* listener, bool first) {
  auto wide = Utf8ToUtf16Z(listener->path);
  uint32_t err = 0;
  return rose_nt_create_named_pipe(wide.data(), first ? 1 : 0, kPipeBufferSize, &err);
}

void Wake(int fd) {
  if (fd < 0) {
    return;
  }
  uint8_t one = 1;
  ssize_t ignored = write(fd, &one, 1);
  (void)ignored;
}

// 阻塞读一根命名管道，把数据追加进 rx 并唤醒 JS；EOF 或错误时置位退出。
void ReadLoop(PipeConn* conn, int wake_write) {
  std::vector<uint8_t> buf(kPipeBufferSize);
  int64_t event = rose_nt_create_event_manual();
  if (event == 0) {
    return;
  }
  std::vector<uint8_t> ov(rose_nt_overlapped_size(), 0);
  while (true) {
    {
      std::lock_guard<std::mutex> lk(conn->mu);
      if (conn->closed) {
        break;
      }
    }
    uint32_t got = 0;
    int pending = 0;
    int eof = 0;
    int cancelled = 0;
    uint32_t err = 0;
    int ok = rose_nt_read_file_async(conn->handle, buf.data(), kPipeBufferSize, event, ov.data(),
                                     &got, &pending, &eof, &cancelled, &err);
    if (ok == 0) {
      break;
    }
    if (pending != 0) {
      uint32_t transferred = 0;
      int is_eof = 0;
      int is_cancelled = 0;
      uint32_t wait_err = 0;
      // 传 0 作为取消事件：连接关闭时由 CancelIo 让等待返回。
      if (rose_nt_wait_overlapped(conn->handle, ov.data(), event, 0, 0, &transferred, &is_eof,
                                  &is_cancelled, &wait_err) == 0) {
        break;
      }
      got = transferred;
      eof = is_eof;
    }
    if (eof != 0 || got == 0) {
      break;
    }
    {
      std::lock_guard<std::mutex> lk(conn->mu);
      conn->rx.append(reinterpret_cast<const char*>(buf.data()), got);
    }
    Wake(wake_write);
  }
  {
    std::lock_guard<std::mutex> lk(conn->mu);
    conn->eof = true;
  }
  Wake(wake_write);
  rose_nt_close_handle(event);
}

void AcceptLoop(PipeListener* listener) {
  bool first = true;
  while (true) {
    {
      std::lock_guard<std::mutex> lk(listener->mu);
      if (listener->closed) {
        return;
      }
    }
    int64_t handle = listener->pending_handle;
    listener->pending_handle = -1;
    if (handle < 0) {
      handle = CreatePipeInstance(listener, first);
      first = false;
      if (handle < 0) {
        return;
      }
    }
    int64_t event = rose_nt_create_event_manual();
    if (event == 0) {
      rose_nt_close_handle(handle);
      return;
    }
    std::vector<uint8_t> ov(rose_nt_overlapped_size(), 0);
    uint32_t err = 0;
    int rc = rose_nt_connect_named_pipe(handle, event, ov.data(), &err);
    if (rc < 0) {
      rose_nt_close_handle(event);
      rose_nt_close_handle(handle);
      return;
    }
    if (rc == 0) {
      uint32_t transferred = 0;
      int is_eof = 0;
      int is_cancelled = 0;
      uint32_t wait_err = 0;
      int ok = rose_nt_wait_overlapped(handle, ov.data(), event, listener->stop_event, 0,
                                       &transferred, &is_eof, &is_cancelled, &wait_err);
      rose_nt_close_handle(event);
      if (ok == 0) {
        rose_nt_close_handle(handle);
        return;
      }
    } else {
      rose_nt_close_handle(event);
    }

    auto conn = std::make_unique<PipeConn>();
    conn->handle = handle;
    int64_t id = 0;
    {
      std::lock_guard<std::mutex> lk(State().mu);
      id = State().next_id++;
      PipeConn* raw = conn.get();
      conn->reader = std::thread([raw, wake = listener->wake_write]() { ReadLoop(raw, wake); });
      State().conns[id] = std::move(conn);
    }
    {
      std::lock_guard<std::mutex> lk(listener->mu);
      listener->accepted.push_back(id);
    }
    Wake(listener->wake_write);

    listener->pending_handle = CreatePipeInstance(listener, false);
  }
}

// listen(path) -> { handle, wakeFd }
JSValue JsListen(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  (void)argc;
  if (argc < 1) {
    return JS_ThrowTypeError(ctx, "listen: path required");
  }
  const char* path = JS_ToCString(ctx, argv[0]);
  if (path == nullptr) {
    return JS_EXCEPTION;
  }
  if (rose_nt_is_windows() == 0) {
    JS_FreeCString(ctx, path);
    errno = ENOSYS;
    return RoseThrowErrno(ctx, "npipe.listen");
  }
  int wake[2] = {-1, -1};
  if (pipe(wake) != 0) {
    JS_FreeCString(ctx, path);
    return RoseThrowErrno(ctx, "npipe.listen: pipe");
  }
  auto listener = std::make_unique<PipeListener>();
  listener->path = path;
  listener->wake_write = wake[1];
  JS_FreeCString(ctx, path);
  listener->stop_event = rose_nt_create_event_manual();
  if (listener->stop_event == 0) {
    close(wake[0]);
    close(wake[1]);
    return JS_ThrowInternalError(ctx, "npipe.listen: CreateEvent failed");
  }
  listener->pending_handle = CreatePipeInstance(listener.get(), true);
  if (listener->pending_handle < 0) {
    rose_nt_close_handle(listener->stop_event);
    close(wake[0]);
    close(wake[1]);
    return JS_ThrowInternalError(ctx, "npipe.listen: CreateNamedPipe failed");
  }
  {
    std::lock_guard<std::mutex> lk(State().mu);
    State().listener = std::move(listener);
    State().listener->acceptor = std::thread(AcceptLoop, State().listener.get());
  }
  JSValue out = JS_NewObject(ctx);
  JS_SetPropertyStr(ctx, out, "wakeFd", JS_NewInt32(ctx, wake[0]));
  return out;
}

// takeAccepted() -> number[]
JSValue JsTakeAccepted(JSContext* ctx, JSValueConst, int, JSValueConst*) {
  std::deque<int64_t> taken;
  {
    std::lock_guard<std::mutex> lk(State().mu);
    if (!State().listener) {
      return JS_NewArray(ctx);
    }
    std::lock_guard<std::mutex> listener_lk(State().listener->mu);
    taken.swap(State().listener->accepted);
  }
  JSValue array = JS_NewArray(ctx);
  uint32_t index = 0;
  for (int64_t id : taken) {
    JS_SetPropertyUint32(ctx, array, index++, JS_NewInt64(ctx, id));
  }
  return array;
}

PipeConn* ConnOf(int64_t id) {
  auto it = State().conns.find(id);
  return it == State().conns.end() ? nullptr : it->second.get();
}

// read(id, maxBytes) -> ArrayBuffer | null
JSValue JsRead(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  (void)argc;
  int64_t id = 0;
  int32_t cap = 65536;
  if (JS_ToInt64(ctx, &id, argv[0]) < 0) {
    return JS_EXCEPTION;
  }
  if (argc > 1) {
    JS_ToInt32(ctx, &cap, argv[1]);
  }
  std::lock_guard<std::mutex> lk(State().mu);
  PipeConn* conn = ConnOf(id);
  if (conn == nullptr) {
    return JS_NULL;
  }
  std::lock_guard<std::mutex> conn_lk(conn->mu);
  if (conn->rx.empty()) {
    return JS_NULL;
  }
  size_t n = std::min<size_t>(conn->rx.size(), static_cast<size_t>(cap));
  JSValue out = JS_NewArrayBufferCopy(ctx, reinterpret_cast<const uint8_t*>(conn->rx.data()), n);
  conn->rx.erase(0, n);
  return out;
}

// write(id, bytes) -> void（同步写完）
JSValue JsWrite(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  (void)argc;
  int64_t id = 0;
  if (JS_ToInt64(ctx, &id, argv[0]) < 0) {
    return JS_EXCEPTION;
  }
  const uint8_t* data = nullptr;
  size_t len = 0;
  if (!RoseBytes(ctx, argv[1], &data, &len)) {
    return JS_EXCEPTION;
  }
  std::lock_guard<std::mutex> lk(State().mu);
  PipeConn* conn = ConnOf(id);
  if (conn == nullptr) {
    return JS_ThrowInternalError(ctx, "npipe.write: unknown connection");
  }
  size_t written = 0;
  std::vector<uint8_t> ov(rose_nt_overlapped_size(), 0);
  while (written < len) {
    int64_t event = rose_nt_create_event_manual();
    if (event == 0) {
      return JS_ThrowInternalError(ctx, "npipe.write: CreateEvent failed");
    }
    uint32_t chunk = static_cast<uint32_t>(std::min<size_t>(len - written, kPipeBufferSize));
    uint32_t n = 0;
    int pending = 0;
    uint32_t err = 0;
    int ok = rose_nt_write_file_async(conn->handle, data + written, chunk, event, ov.data(), &n,
                                      &pending, &err);
    if (ok == 0) {
      rose_nt_close_handle(event);
      return JS_ThrowInternalError(ctx, "npipe.write: WriteFile failed: %u", err);
    }
    if (pending != 0) {
      uint32_t transferred = 0;
      int is_eof = 0;
      int is_cancelled = 0;
      uint32_t wait_err = 0;
      if (rose_nt_wait_overlapped(conn->handle, ov.data(), event, 0, 0, &transferred, &is_eof,
                                  &is_cancelled, &wait_err) == 0) {
        rose_nt_close_handle(event);
        return JS_ThrowInternalError(ctx, "npipe.write: WriteFile wait failed: %u", wait_err);
      }
      n = transferred;
    }
    rose_nt_close_handle(event);
    written += n;
  }
  return JS_UNDEFINED;
}

bool AtEof(int64_t id) {
  std::lock_guard<std::mutex> lk(State().mu);
  PipeConn* conn = ConnOf(id);
  if (conn == nullptr) {
    return true;
  }
  std::lock_guard<std::mutex> conn_lk(conn->mu);
  return conn->eof && conn->rx.empty();
}

// eof(id) -> bool
JSValue JsEof(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  (void)argc;
  int64_t id = 0;
  if (JS_ToInt64(ctx, &id, argv[0]) < 0) {
    return JS_EXCEPTION;
  }
  return JS_NewBool(ctx, AtEof(id));
}

// close(id) -> void
JSValue JsClose(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  (void)argc;
  int64_t id = 0;
  if (JS_ToInt64(ctx, &id, argv[0]) < 0) {
    return JS_EXCEPTION;
  }
  std::unique_ptr<PipeConn> conn;
  {
    std::lock_guard<std::mutex> lk(State().mu);
    auto it = State().conns.find(id);
    if (it == State().conns.end()) {
      return JS_UNDEFINED;
    }
    conn = std::move(it->second);
    State().conns.erase(it);
  }
  {
    std::lock_guard<std::mutex> lk(conn->mu);
    conn->closed = true;
  }
  rose_nt_cancel_io(conn->handle, nullptr);
  rose_nt_disconnect_and_close_pipe(conn->handle);
  if (conn->reader.joinable()) {
    conn->reader.join();
  }
  return JS_UNDEFINED;
}

// shutdownWrite(id)
JSValue JsShutdownWrite(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  (void)argc;
  int64_t id = 0;
  if (JS_ToInt64(ctx, &id, argv[0]) < 0) {
    return JS_EXCEPTION;
  }
  std::lock_guard<std::mutex> lk(State().mu);
  PipeConn* conn = ConnOf(id);
  if (conn == nullptr) {
    return JS_UNDEFINED;
  }
  int64_t event = rose_nt_create_event_manual();
  if (event == 0) {
    return JS_UNDEFINED;
  }
  std::vector<uint8_t> ov(rose_nt_overlapped_size(), 0);
  uint32_t n = 0;
  int pending = 0;
  uint32_t err = 0;
  int ok = rose_nt_write_file_async(conn->handle, "", 0, event, ov.data(), &n, &pending, &err);
  if (ok != 0 && pending != 0) {
    uint32_t transferred = 0;
    int is_eof = 0;
    int is_cancelled = 0;
    uint32_t wait_err = 0;
    rose_nt_wait_overlapped(conn->handle, ov.data(), event, 0, 0, &transferred, &is_eof,
                            &is_cancelled, &wait_err);
  }
  rose_nt_close_handle(event);
  return JS_UNDEFINED;
}

struct NpipeExport {
  const char* name;
  JSCFunction* fn;
  int argc;
};

const NpipeExport kNpipeExports[] = {
    {"listen", JsListen, 1},
    {"takeAccepted", JsTakeAccepted, 0},
    {"read", JsRead, 2},
    {"write", JsWrite, 2},
    {"eof", JsEof, 1},
    {"close", JsClose, 1},
    {"shutdownWrite", JsShutdownWrite, 1},
};

int NpipeInit(JSContext* ctx, JSModuleDef* m) {
  for (const auto& entry : kNpipeExports) {
    JS_SetModuleExport(ctx, m, entry.name, JS_NewCFunction(ctx, entry.fn, entry.name, entry.argc));
  }
  return 0;
}

}  // namespace

extern "C" JSModuleDef* rose_init_npipe(JSContext* ctx, const char* module_name) {
  JSModuleDef* m = JS_NewCModule(ctx, module_name, NpipeInit);
  if (m == nullptr) {
    return nullptr;
  }
  for (const auto& entry : kNpipeExports) {
    JS_AddModuleExport(ctx, m, entry.name);
  }
  return m;
}
