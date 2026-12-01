// rose:h2 —— 把 nghttp2 包成"喂字节/取字节 + 提交帧"的拉取式接口。
//
// 这里没有线程、没有事件循环，也没有协议状态机：连接、窗口、重试、gRPC 分帧与
// 请求生命周期都在 TypeScript。C++ 只负责把 nghttp2 的回调转成事件对象。

#include <nghttp2/nghttp2.h>

#include <deque>
#include <memory>
#include <string>
#include <unordered_map>
#include <utility>
#include <vector>

#include "rose_module.h"

namespace {

using rose::RoseBytes;
using rose::RoseThrowErrno;

struct Stream {
  int32_t id = 0;
  std::deque<std::string> out;
  size_t offset = 0;
  bool eof_after_data = false;
  std::vector<std::pair<std::string, std::string>> headers;
};

struct Session {
  nghttp2_session* session = nullptr;
  JSContext* ctx = nullptr;
  JSValue events = JS_UNDEFINED;
  std::unordered_map<int32_t, std::unique_ptr<Stream>> streams;
  std::string error;
};

Session* SessionOf(JSContext* ctx, JSValueConst value) {
  int64_t handle = 0;
  if (JS_ToInt64(ctx, &handle, value) < 0) {
    return nullptr;
  }
  return reinterpret_cast<Session*>(static_cast<intptr_t>(handle));
}

void PushEvent(Session* st, JSValue event) {
  uint32_t len = 0;
  JSValue got = JS_GetPropertyStr(st->ctx, st->events, "length");
  JS_ToUint32(st->ctx, &len, got);
  JS_FreeValue(st->ctx, got);
  JS_SetPropertyUint32(st->ctx, st->events, len, event);
}

JSValue MakeHeaderArray(Session* st, const std::vector<std::pair<std::string, std::string>>& hdrs) {
  JSContext* ctx = st->ctx;
  JSValue array = JS_NewArray(ctx);
  for (size_t i = 0; i < hdrs.size(); ++i) {
    JSValue pair = JS_NewArray(ctx);
    JS_SetPropertyUint32(ctx, pair, 0,
                         JS_NewStringLen(ctx, hdrs[i].first.data(), hdrs[i].first.size()));
    JS_SetPropertyUint32(ctx, pair, 1,
                         JS_NewStringLen(ctx, hdrs[i].second.data(), hdrs[i].second.size()));
    JS_SetPropertyUint32(ctx, array, static_cast<uint32_t>(i), pair);
  }
  return array;
}

int OnBeginHeaders(nghttp2_session*, const nghttp2_frame* frame, void* user_data) {
  auto* st = static_cast<Session*>(user_data);
  auto it = st->streams.find(frame->hd.stream_id);
  if (it == st->streams.end()) {
    // 服务端在被请求时还没有 Stream，先建一个，后续头部/数据事件才有落点。
    auto holder = std::make_unique<Stream>();
    holder->id = frame->hd.stream_id;
    it = st->streams.emplace(frame->hd.stream_id, std::move(holder)).first;
  }
  it->second->headers.clear();
  return 0;
}

int OnHeader(nghttp2_session*, const nghttp2_frame* frame, const uint8_t* name, size_t namelen,
             const uint8_t* value, size_t valuelen, uint8_t, void* user_data) {
  auto* st = static_cast<Session*>(user_data);
  auto it = st->streams.find(frame->hd.stream_id);
  if (it == st->streams.end()) {
    return 0;
  }
  it->second->headers.emplace_back(std::string(reinterpret_cast<const char*>(name), namelen),
                                   std::string(reinterpret_cast<const char*>(value), valuelen));
  return 0;
}

int OnDataChunkRecv(nghttp2_session*, uint8_t, int32_t stream_id, const uint8_t* data, size_t len,
                    void* user_data) {
  auto* st = static_cast<Session*>(user_data);
  JSValue event = JS_NewObject(st->ctx);
  JS_SetPropertyStr(st->ctx, event, "type", JS_NewString(st->ctx, "data"));
  JS_SetPropertyStr(st->ctx, event, "streamId", JS_NewInt32(st->ctx, stream_id));
  JS_SetPropertyStr(st->ctx, event, "data", JS_NewArrayBufferCopy(st->ctx, data, len));
  PushEvent(st, event);
  return 0;
}

int OnFrameRecv(nghttp2_session*, const nghttp2_frame* frame, void* user_data) {
  auto* st = static_cast<Session*>(user_data);
  switch (frame->hd.type) {
    case NGHTTP2_HEADERS: {
      auto it = st->streams.find(frame->hd.stream_id);
      if (it == st->streams.end()) {
        break;
      }
      JSValue event = JS_NewObject(st->ctx);
      JS_SetPropertyStr(st->ctx, event, "type", JS_NewString(st->ctx, "headers"));
      JS_SetPropertyStr(st->ctx, event, "streamId", JS_NewInt32(st->ctx, frame->hd.stream_id));
      JS_SetPropertyStr(st->ctx, event, "headers", MakeHeaderArray(st, it->second->headers));
      JS_SetPropertyStr(st->ctx, event, "endStream",
                        JS_NewBool(st->ctx, (frame->hd.flags & NGHTTP2_FLAG_END_STREAM) != 0));
      PushEvent(st, event);
      break;
    }
    case NGHTTP2_DATA: {
      if ((frame->hd.flags & NGHTTP2_FLAG_END_STREAM) != 0) {
        JSValue event = JS_NewObject(st->ctx);
        JS_SetPropertyStr(st->ctx, event, "type", JS_NewString(st->ctx, "endStream"));
        JS_SetPropertyStr(st->ctx, event, "streamId", JS_NewInt32(st->ctx, frame->hd.stream_id));
        PushEvent(st, event);
      }
      break;
    }
    case NGHTTP2_SETTINGS: {
      if ((frame->hd.flags & NGHTTP2_FLAG_ACK) != 0) {
        JSValue event = JS_NewObject(st->ctx);
        JS_SetPropertyStr(st->ctx, event, "type", JS_NewString(st->ctx, "settingsAck"));
        PushEvent(st, event);
      }
      break;
    }
    case NGHTTP2_GOAWAY: {
      JSValue event = JS_NewObject(st->ctx);
      JS_SetPropertyStr(st->ctx, event, "type", JS_NewString(st->ctx, "goaway"));
      JS_SetPropertyStr(st->ctx, event, "code",
                        JS_NewInt32(st->ctx, static_cast<int32_t>(frame->goaway.error_code)));
      PushEvent(st, event);
      break;
    }
    default:
      break;
  }
  return 0;
}

int OnStreamClose(nghttp2_session*, int32_t stream_id, uint32_t error_code, void* user_data) {
  auto* st = static_cast<Session*>(user_data);
  JSValue event = JS_NewObject(st->ctx);
  JS_SetPropertyStr(st->ctx, event, "type", JS_NewString(st->ctx, "streamClose"));
  JS_SetPropertyStr(st->ctx, event, "streamId", JS_NewInt32(st->ctx, stream_id));
  JS_SetPropertyStr(st->ctx, event, "code", JS_NewInt64(st->ctx, error_code));
  PushEvent(st, event);
  st->streams.erase(stream_id);
  return 0;
}

ssize_t ReadCallback(nghttp2_session*, int32_t stream_id, uint8_t* buf, size_t length,
                     uint32_t* data_flags, nghttp2_data_source* source, void*) {
  auto* stream = static_cast<Stream*>(source->ptr);
  if (stream == nullptr || stream->out.empty()) {
    return NGHTTP2_ERR_DEFERRED;
  }
  std::string& chunk = stream->out.front();
  size_t remain = chunk.size() - stream->offset;
  size_t n = remain < length ? remain : length;
  memcpy(buf, chunk.data() + stream->offset, n);
  stream->offset += n;
  if (stream->offset >= chunk.size()) {
    stream->out.pop_front();
    stream->offset = 0;
    if (stream->out.empty() && stream->eof_after_data) {
      *data_flags |= NGHTTP2_DATA_FLAG_EOF;
    }
  }
  (void)stream_id;
  return static_cast<ssize_t>(n);
}

JSValue BuildSession(JSContext* ctx, bool server) {
  auto* st = new Session();
  st->ctx = ctx;
  st->events = JS_NewArray(ctx);
  nghttp2_session_callbacks* callbacks = nullptr;
  nghttp2_session_callbacks_new(&callbacks);
  nghttp2_session_callbacks_set_on_begin_headers_callback(callbacks, OnBeginHeaders);
  nghttp2_session_callbacks_set_on_header_callback(callbacks, OnHeader);
  nghttp2_session_callbacks_set_on_data_chunk_recv_callback(callbacks, OnDataChunkRecv);
  nghttp2_session_callbacks_set_on_frame_recv_callback(callbacks, OnFrameRecv);
  nghttp2_session_callbacks_set_on_stream_close_callback(callbacks, OnStreamClose);
  int rc = server ? nghttp2_session_server_new(&st->session, callbacks, st)
                  : nghttp2_session_client_new(&st->session, callbacks, st);
  nghttp2_session_callbacks_del(callbacks);
  if (rc != 0) {
    JS_FreeValue(ctx, st->events);
    delete st;
    JS_ThrowInternalError(ctx, "nghttp2 session init failed: %d", rc);
    return JS_EXCEPTION;
  }
  nghttp2_settings_entry settings = {NGHTTP2_SETTINGS_MAX_CONCURRENT_STREAMS, 128};
  nghttp2_submit_settings(st->session, NGHTTP2_FLAG_NONE, &settings, 1);
  return JS_NewInt64(ctx, static_cast<int64_t>(reinterpret_cast<intptr_t>(st)));
}

JSValue JsServer(JSContext* ctx, JSValueConst, int, JSValueConst*) {
  return BuildSession(ctx, true);
}

JSValue JsClient(JSContext* ctx, JSValueConst, int, JSValueConst*) {
  return BuildSession(ctx, false);
}

// recv(session, bytes) -> void
JSValue JsRecv(JSContext* ctx, JSValueConst, int, JSValueConst* argv) {
  Session* st = SessionOf(ctx, argv[0]);
  if (st == nullptr) {
    return JS_EXCEPTION;
  }
  const uint8_t* data = nullptr;
  size_t len = 0;
  if (!RoseBytes(ctx, argv[1], &data, &len)) {
    return JS_EXCEPTION;
  }
  ssize_t consumed = nghttp2_session_mem_recv(st->session, data, len);
  if (consumed < 0) {
    return JS_ThrowInternalError(ctx, "nghttp2 recv failed: %s",
                                 nghttp2_strerror(static_cast<int>(consumed)));
  }
  return JS_UNDEFINED;
}

// send(session) -> ArrayBuffer | null
JSValue JsSend(JSContext* ctx, JSValueConst, int, JSValueConst* argv) {
  Session* st = SessionOf(ctx, argv[0]);
  if (st == nullptr) {
    return JS_EXCEPTION;
  }
  std::string out;
  while (true) {
    const uint8_t* data = nullptr;
    ssize_t len = nghttp2_session_mem_send(st->session, &data);
    if (len < 0) {
      return JS_ThrowInternalError(ctx, "nghttp2 send failed: %s",
                                   nghttp2_strerror(static_cast<int>(len)));
    }
    if (len == 0) {
      break;
    }
    out.append(reinterpret_cast<const char*>(data), static_cast<size_t>(len));
    if (out.size() > 1u << 20) {
      break;
    }
  }
  if (out.empty()) {
    return JS_NULL;
  }
  return JS_NewArrayBufferCopy(ctx, reinterpret_cast<const uint8_t*>(out.data()), out.size());
}

JSValue JsTakeEvents(JSContext* ctx, JSValueConst, int, JSValueConst* argv) {
  Session* st = SessionOf(ctx, argv[0]);
  if (st == nullptr) {
    return JS_EXCEPTION;
  }
  JSValue events = st->events;
  st->events = JS_NewArray(ctx);
  return events;
}

bool ReadHeaders(JSContext* ctx, JSValueConst value, std::vector<nghttp2_nv>* out) {
  uint32_t len = 0;
  JSValue length_value = JS_GetPropertyStr(ctx, value, "length");
  if (JS_ToUint32(ctx, &len, length_value) < 0) {
    JS_FreeValue(ctx, length_value);
    return false;
  }
  JS_FreeValue(ctx, length_value);
  out->reserve(len);
  for (uint32_t i = 0; i < len; ++i) {
    JSValue pair = JS_GetPropertyUint32(ctx, value, i);
    JSValue name_value = JS_GetPropertyUint32(ctx, pair, 0);
    JSValue value_value = JS_GetPropertyUint32(ctx, pair, 1);
    const char* name = JS_ToCString(ctx, name_value);
    const char* val = JS_ToCString(ctx, value_value);
    bool ok = name != nullptr && val != nullptr;
    if (ok) {
      nghttp2_nv nv = {reinterpret_cast<uint8_t*>(const_cast<char*>(name)),
                       reinterpret_cast<uint8_t*>(const_cast<char*>(val)), strlen(name),
                       strlen(val), NGHTTP2_NV_FLAG_NONE};
      out->push_back(nv);
    }
    if (name != nullptr)
      JS_FreeCString(ctx, name);
    if (val != nullptr)
      JS_FreeCString(ctx, val);
    JS_FreeValue(ctx, name_value);
    JS_FreeValue(ctx, value_value);
    JS_FreeValue(ctx, pair);
    if (!ok) {
      return false;
    }
  }
  return true;
}

// submitRequest(session, method, path, authority, headers, endStream) -> streamId
JSValue JsSubmitRequest(JSContext* ctx, JSValueConst, int, JSValueConst* argv) {
  Session* st = SessionOf(ctx, argv[0]);
  if (st == nullptr) {
    return JS_EXCEPTION;
  }
  const char* method = JS_ToCString(ctx, argv[1]);
  const char* path = JS_ToCString(ctx, argv[2]);
  const char* authority = JS_ToCString(ctx, argv[3]);
  if (method == nullptr || path == nullptr || authority == nullptr) {
    if (method)
      JS_FreeCString(ctx, method);
    if (path)
      JS_FreeCString(ctx, path);
    if (authority)
      JS_FreeCString(ctx, authority);
    return JS_EXCEPTION;
  }
  std::vector<nghttp2_nv> nva;
  auto add = [&nva](const char* name, const char* value) {
    nva.push_back(nghttp2_nv{reinterpret_cast<uint8_t*>(const_cast<char*>(name)),
                             reinterpret_cast<uint8_t*>(const_cast<char*>(value)), strlen(name),
                             strlen(value), NGHTTP2_NV_FLAG_NONE});
  };
  add(":method", method);
  if (strcmp(method, "CONNECT") != 0) {
    add(":path", path);
  }
  add(":scheme", "http");
  add(":authority", authority);
  std::vector<nghttp2_nv> extra;
  if (!ReadHeaders(ctx, argv[4], &extra)) {
    JS_FreeCString(ctx, method);
    JS_FreeCString(ctx, path);
    JS_FreeCString(ctx, authority);
    return JS_EXCEPTION;
  }
  nva.insert(nva.end(), extra.begin(), extra.end());
  bool end_stream = JS_ToBool(ctx, argv[5]) > 0;

  // 先建 Stream 再提交，回调里才能找到它。
  auto holder = std::make_unique<Stream>();
  nghttp2_data_provider provider = {};
  provider.read_callback = ReadCallback;

  // nghttp2 提交时复制 nv，但 data provider 的 source 需要稳定地址：先占位再填 id。
  Stream* raw = holder.get();
  provider.source.ptr = raw;
  int32_t stream_id = nghttp2_submit_request(st->session, nullptr, nva.data(), nva.size(),
                                             end_stream ? nullptr : &provider, raw);
  JS_FreeCString(ctx, method);
  JS_FreeCString(ctx, path);
  JS_FreeCString(ctx, authority);
  if (stream_id < 0) {
    return JS_ThrowInternalError(ctx, "submitRequest failed: %s", nghttp2_strerror(stream_id));
  }
  raw->id = stream_id;
  st->streams[stream_id] = std::move(holder);
  return JS_NewInt32(ctx, stream_id);
}

// submitResponse(session, streamId, headers, endStream) -> void
JSValue JsSubmitResponse(JSContext* ctx, JSValueConst, int, JSValueConst* argv) {
  Session* st = SessionOf(ctx, argv[0]);
  if (st == nullptr) {
    return JS_EXCEPTION;
  }
  int32_t stream_id = 0;
  if (JS_ToInt32(ctx, &stream_id, argv[1]) < 0) {
    return JS_EXCEPTION;
  }
  std::vector<nghttp2_nv> nva;
  if (!ReadHeaders(ctx, argv[2], &nva)) {
    return JS_EXCEPTION;
  }
  bool end_stream = JS_ToBool(ctx, argv[3]) > 0;
  auto it = st->streams.find(stream_id);
  if (it == st->streams.end()) {
    it = st->streams.emplace(stream_id, std::make_unique<Stream>()).first;
    it->second->id = stream_id;
  }
  nghttp2_data_provider provider = {};
  provider.read_callback = ReadCallback;
  provider.source.ptr = it->second.get();
  int rc = nghttp2_submit_headers(
      st->session, end_stream ? NGHTTP2_FLAG_END_STREAM : NGHTTP2_FLAG_NONE, stream_id, nullptr,
      nva.data(), nva.size(), end_stream ? nullptr : &provider);
  if (rc != 0) {
    return JS_ThrowInternalError(ctx, "submitResponse failed: %s", nghttp2_strerror(rc));
  }
  return JS_UNDEFINED;
}

// submitData(session, streamId, bytes, endStream) -> void
JSValue JsSubmitData(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  (void)argc;
  Session* st = SessionOf(ctx, argv[0]);
  if (st == nullptr) {
    return JS_EXCEPTION;
  }
  int32_t stream_id = 0;
  if (JS_ToInt32(ctx, &stream_id, argv[1]) < 0) {
    return JS_EXCEPTION;
  }
  const uint8_t* data = nullptr;
  size_t len = 0;
  if (!RoseBytes(ctx, argv[2], &data, &len)) {
    return JS_EXCEPTION;
  }
  bool end_stream = JS_ToBool(ctx, argv[3]) > 0;
  auto it = st->streams.find(stream_id);
  if (it == st->streams.end()) {
    return JS_UNDEFINED;
  }
  Stream* stream = it->second.get();
  stream->out.emplace_back(reinterpret_cast<const char*>(data), len);
  stream->eof_after_data = end_stream;
  int rc = nghttp2_session_resume_data(st->session, stream_id);
  if (rc < 0 && rc != NGHTTP2_ERR_INVALID_ARGUMENT) {
    return JS_ThrowInternalError(ctx, "submitData failed: %s", nghttp2_strerror(rc));
  }
  return JS_UNDEFINED;
}

// submitTrailers(session, streamId, headers) -> void
JSValue JsSubmitTrailers(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  (void)argc;
  Session* st = SessionOf(ctx, argv[0]);
  if (st == nullptr) {
    return JS_EXCEPTION;
  }
  int32_t stream_id = 0;
  if (JS_ToInt32(ctx, &stream_id, argv[1]) < 0) {
    return JS_EXCEPTION;
  }
  std::vector<nghttp2_nv> nva;
  if (!ReadHeaders(ctx, argv[2], &nva)) {
    return JS_EXCEPTION;
  }
  int rc = nghttp2_submit_trailer(st->session, stream_id, nva.data(), nva.size());
  if (rc != 0) {
    return JS_ThrowInternalError(ctx, "submitTrailers failed: %s", nghttp2_strerror(rc));
  }
  return JS_UNDEFINED;
}

// rst(session, streamId, code) -> void
JSValue JsRst(JSContext* ctx, JSValueConst, int argc, JSValueConst* argv) {
  (void)argc;
  Session* st = SessionOf(ctx, argv[0]);
  if (st == nullptr) {
    return JS_EXCEPTION;
  }
  int32_t stream_id = 0;
  int32_t code = NGHTTP2_CANCEL;
  if (JS_ToInt32(ctx, &stream_id, argv[1]) < 0) {
    return JS_EXCEPTION;
  }
  if (argc > 2) {
    JS_ToInt32(ctx, &code, argv[2]);
  }
  nghttp2_submit_rst_stream(st->session, NGHTTP2_FLAG_NONE, stream_id, code);
  return JS_UNDEFINED;
}

JSValue JsWantsRead(JSContext* ctx, JSValueConst, int, JSValueConst* argv) {
  Session* st = SessionOf(ctx, argv[0]);
  if (st == nullptr) {
    return JS_EXCEPTION;
  }
  return JS_NewBool(ctx, nghttp2_session_want_read(st->session) != 0);
}

JSValue JsWantsWrite(JSContext* ctx, JSValueConst, int, JSValueConst* argv) {
  Session* st = SessionOf(ctx, argv[0]);
  if (st == nullptr) {
    return JS_EXCEPTION;
  }
  return JS_NewBool(ctx, nghttp2_session_want_write(st->session) != 0);
}

JSValue JsClose(JSContext* ctx, JSValueConst, int, JSValueConst* argv) {
  Session* st = SessionOf(ctx, argv[0]);
  if (st == nullptr) {
    return JS_EXCEPTION;
  }
  nghttp2_session_del(st->session);
  JS_FreeValue(ctx, st->events);
  delete st;
  return JS_UNDEFINED;
}

struct H2Export {
  const char* name;
  JSCFunction* fn;
  int argc;
};

const H2Export kH2Exports[] = {
    {"server", JsServer, 0},
    {"client", JsClient, 0},
    {"recv", JsRecv, 2},
    {"send", JsSend, 1},
    {"takeEvents", JsTakeEvents, 1},
    {"submitRequest", JsSubmitRequest, 6},
    {"submitResponse", JsSubmitResponse, 4},
    {"submitData", JsSubmitData, 4},
    {"submitTrailers", JsSubmitTrailers, 3},
    {"rst", JsRst, 3},
    {"wantsRead", JsWantsRead, 1},
    {"wantsWrite", JsWantsWrite, 1},
    {"close", JsClose, 1},
};

int H2Init(JSContext* ctx, JSModuleDef* m) {
  for (const auto& entry : kH2Exports) {
    JS_SetModuleExport(ctx, m, entry.name, JS_NewCFunction(ctx, entry.fn, entry.name, entry.argc));
  }
  return 0;
}

}  // namespace

extern "C" JSModuleDef* rose_init_h2(JSContext* ctx, const char* module_name) {
  JSModuleDef* m = JS_NewCModule(ctx, module_name, H2Init);
  if (m == nullptr) {
    return nullptr;
  }
  for (const auto& entry : kH2Exports) {
    JS_AddModuleExport(ctx, m, entry.name);
  }
  return m;
}
