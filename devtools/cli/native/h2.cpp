// devtools:h2 —— nghttp2 的原生类封装（Http2Session），只做帧编解码与回调收集。
// 连接 I/O、事件循环、gRPC 分帧、CONNECT 连接池与会话生命周期都在 TypeScript（ts/node/http2.ts）。

#include <nghttp2/nghttp2.h>

#include <cstring>
#include <deque>
#include <memory>
#include <string>
#include <unordered_map>
#include <utility>
#include <vector>

#include "devtools_module.h"

namespace {

using devtools::DevToolsBytes;

constexpr int32_t kDefaultMaxConcurrentStreams = 128;
constexpr int32_t kDefaultInitialStreamWindow = 1024 * 1024;
constexpr int32_t kDefaultInitialConnWindow = 4 * 1024 * 1024;
constexpr size_t kMaxSendBatchBytes = 1024 * 1024;

using HeaderPair = std::pair<std::string, std::string>;
using HeaderPairs = std::vector<HeaderPair>;

struct Stream {
  int32_t id = 0;
  std::deque<std::string> out;
  size_t offset = 0;
  bool eof_after_data = false;
  bool has_trailers = false;
  bool trailers_submitted = false;
  bool recv_eof = false;
  HeaderPairs pending_trailers;
  HeaderPairs recv_headers;
  nghttp2_headers_category recv_cat = NGHTTP2_HCAT_REQUEST;
};

struct H2Session {
  nghttp2_session* session = nullptr;
  JSContext* ctx = nullptr;
  bool is_server = false;
  JSValue events = JS_UNDEFINED;
  std::unordered_map<int32_t, std::unique_ptr<Stream>> streams;

  void Close(JSRuntime* rt) {
    if (session != nullptr) {
      nghttp2_session_del(session);
      session = nullptr;
    }
    streams.clear();
    if (!JS_IsUndefined(events)) {
      JS_FreeValueRT(rt, events);
      events = JS_UNDEFINED;
    }
  }
};

JSClassID g_h2_session_class_id = 0;

void H2SessionFinalizer(JSRuntime* rt, JSValue val) {
  auto* st = static_cast<H2Session*>(JS_GetOpaque(val, g_h2_session_class_id));
  if (st != nullptr) {
    st->Close(rt);
    delete st;
    JS_SetOpaque(val, nullptr);
  }
}

void H2SessionGcMark(JSRuntime* rt, JSValueConst val, JS_MarkFunc* mark_func) {
  auto* st = static_cast<H2Session*>(JS_GetOpaque(val, g_h2_session_class_id));
  if (st != nullptr && !JS_IsUndefined(st->events)) {
    JS_MarkValue(rt, st->events, mark_func);
  }
}

const JSClassDef kH2SessionClassDef = {
    "Http2Session", H2SessionFinalizer, H2SessionGcMark, nullptr, nullptr,
};

H2Session* GetSession(JSContext* ctx, JSValueConst this_val) {
  auto* st = static_cast<H2Session*>(JS_GetOpaque2(ctx, this_val, g_h2_session_class_id));
  if (st == nullptr) {
    return nullptr;
  }
  if (st->session == nullptr) {
    JS_ThrowInternalError(ctx, "Http2Session is closed");
    return nullptr;
  }
  return st;
}

std::vector<nghttp2_nv> MakeNvList(const HeaderPairs& pairs) {
  std::vector<nghttp2_nv> nva;
  nva.reserve(pairs.size());
  for (const auto& [name, value] : pairs) {
    nva.push_back(nghttp2_nv{
        const_cast<uint8_t*>(reinterpret_cast<const uint8_t*>(name.data())),
        const_cast<uint8_t*>(reinterpret_cast<const uint8_t*>(value.data())),
        name.size(),
        value.size(),
        NGHTTP2_NV_FLAG_NONE,
    });
  }
  return nva;
}

// 完整复制 header 键值对进 std::string，保证指针在 nghttp2_submit_* 期间有效。
bool ReadHeaderPairs(JSContext* ctx, JSValueConst value, HeaderPairs* out) {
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
    JSValue name_val = JS_GetPropertyUint32(ctx, pair, 0);
    JSValue val_val = JS_GetPropertyUint32(ctx, pair, 1);
    size_t name_len = 0;
    size_t val_len = 0;
    const char* name = JS_ToCStringLen(ctx, &name_len, name_val);
    const char* val = JS_ToCStringLen(ctx, &val_len, val_val);
    bool ok = name != nullptr && val != nullptr;
    if (ok) {
      out->emplace_back(std::string(name, name_len), std::string(val, val_len));
    }
    if (name != nullptr) {
      JS_FreeCString(ctx, name);
    }
    if (val != nullptr) {
      JS_FreeCString(ctx, val);
    }
    JS_FreeValue(ctx, name_val);
    JS_FreeValue(ctx, val_val);
    JS_FreeValue(ctx, pair);
    if (!ok) {
      return false;
    }
  }
  return true;
}

void PushEvent(H2Session* st, JSValue event) {
  if (JS_IsUndefined(st->events)) {
    JS_FreeValue(st->ctx, event);
    return;
  }
  uint32_t len = 0;
  JSValue got = JS_GetPropertyStr(st->ctx, st->events, "length");
  JS_ToUint32(st->ctx, &len, got);
  JS_FreeValue(st->ctx, got);
  JS_SetPropertyUint32(st->ctx, st->events, len, event);
}

JSValue MakeHeaderArray(JSContext* ctx, const HeaderPairs& hdrs) {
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
  auto* st = static_cast<H2Session*>(user_data);
  auto it = st->streams.find(frame->hd.stream_id);
  if (it == st->streams.end()) {
    auto holder = std::make_unique<Stream>();
    holder->id = frame->hd.stream_id;
    it = st->streams.emplace(frame->hd.stream_id, std::move(holder)).first;
  }
  it->second->recv_headers.clear();
  it->second->recv_cat = frame->headers.cat;
  return 0;
}

int OnHeader(nghttp2_session*, const nghttp2_frame* frame, const uint8_t* name, size_t namelen,
             const uint8_t* value, size_t valuelen, uint8_t, void* user_data) {
  auto* st = static_cast<H2Session*>(user_data);
  auto it = st->streams.find(frame->hd.stream_id);
  if (it == st->streams.end()) {
    return 0;
  }
  it->second->recv_headers.emplace_back(
      std::string(reinterpret_cast<const char*>(name), namelen),
      std::string(reinterpret_cast<const char*>(value), valuelen));
  return 0;
}

int OnDataChunkRecv(nghttp2_session*, uint8_t, int32_t stream_id, const uint8_t* data, size_t len,
                    void* user_data) {
  auto* st = static_cast<H2Session*>(user_data);
  JSValue event = JS_NewObject(st->ctx);
  JS_SetPropertyStr(st->ctx, event, "type", JS_NewString(st->ctx, "data"));
  JS_SetPropertyStr(st->ctx, event, "streamId", JS_NewInt32(st->ctx, stream_id));
  JS_SetPropertyStr(st->ctx, event, "data", JS_NewUint8ArrayCopy(st->ctx, data, len));
  PushEvent(st, event);
  return 0;
}

int OnFrameRecv(nghttp2_session*, const nghttp2_frame* frame, void* user_data) {
  auto* st = static_cast<H2Session*>(user_data);
  switch (frame->hd.type) {
    case NGHTTP2_HEADERS: {
      auto it = st->streams.find(frame->hd.stream_id);
      if (it == st->streams.end()) {
        break;
      }
      bool end_stream = (frame->hd.flags & NGHTTP2_FLAG_END_STREAM) != 0;
      if (end_stream) {
        it->second->recv_eof = true;
      }
      bool is_trailers = (it->second->recv_cat == NGHTTP2_HCAT_HEADERS);
      JSValue event = JS_NewObject(st->ctx);
      JS_SetPropertyStr(st->ctx, event, "type", JS_NewString(st->ctx, "headers"));
      JS_SetPropertyStr(st->ctx, event, "streamId", JS_NewInt32(st->ctx, frame->hd.stream_id));
      JS_SetPropertyStr(st->ctx, event, "headers",
                        MakeHeaderArray(st->ctx, it->second->recv_headers));
      JS_SetPropertyStr(st->ctx, event, "endStream", JS_NewBool(st->ctx, end_stream));
      JS_SetPropertyStr(st->ctx, event, "isTrailers", JS_NewBool(st->ctx, is_trailers));
      PushEvent(st, event);
      break;
    }
    case NGHTTP2_DATA: {
      if ((frame->hd.flags & NGHTTP2_FLAG_END_STREAM) != 0) {
        auto it = st->streams.find(frame->hd.stream_id);
        if (it != st->streams.end()) {
          it->second->recv_eof = true;
        }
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
      JS_SetPropertyStr(st->ctx, event, "lastStreamId",
                        JS_NewInt32(st->ctx, frame->goaway.last_stream_id));
      JS_SetPropertyStr(st->ctx, event, "code",
                        JS_NewInt64(st->ctx, static_cast<int64_t>(frame->goaway.error_code)));
      PushEvent(st, event);
      break;
    }
    default:
      break;
  }
  return 0;
}

int OnFrameSend(nghttp2_session* session, const nghttp2_frame* frame, void* user_data) {
  auto* st = static_cast<H2Session*>(user_data);
  // RFC 9113 §8.1：服务端发完带 END_STREAM 的响应或 trailers 后，若对端仍在发送请求体，
  // 用 RST_STREAM(NO_ERROR) 通知客户端停止继续发送。
  if (st->is_server && frame->hd.type == NGHTTP2_HEADERS &&
      (frame->hd.flags & NGHTTP2_FLAG_END_STREAM) != 0) {
    auto it = st->streams.find(frame->hd.stream_id);
    if (it != st->streams.end() && !it->second->recv_eof) {
      nghttp2_submit_rst_stream(session, NGHTTP2_FLAG_NONE, frame->hd.stream_id, NGHTTP2_NO_ERROR);
    }
  }
  return 0;
}

int OnStreamClose(nghttp2_session*, int32_t stream_id, uint32_t error_code, void* user_data) {
  auto* st = static_cast<H2Session*>(user_data);
  JSValue event = JS_NewObject(st->ctx);
  JS_SetPropertyStr(st->ctx, event, "type", JS_NewString(st->ctx, "streamClose"));
  JS_SetPropertyStr(st->ctx, event, "streamId", JS_NewInt32(st->ctx, stream_id));
  JS_SetPropertyStr(st->ctx, event, "code", JS_NewInt64(st->ctx, static_cast<int64_t>(error_code)));
  PushEvent(st, event);
  st->streams.erase(stream_id);
  return 0;
}

ssize_t DataReadCallback(nghttp2_session* session, int32_t stream_id, uint8_t* buf, size_t length,
                         uint32_t* data_flags, nghttp2_data_source* source, void*) {
  auto* stream = static_cast<Stream*>(source->ptr);
  if (stream == nullptr) {
    return NGHTTP2_ERR_TEMPORAL_CALLBACK_FAILURE;
  }
  if (!stream->out.empty()) {
    std::string& chunk = stream->out.front();
    size_t remain = chunk.size() - stream->offset;
    size_t n = remain < length ? remain : length;
    memcpy(buf, chunk.data() + stream->offset, n);
    stream->offset += n;
    if (stream->offset >= chunk.size()) {
      stream->out.pop_front();
      stream->offset = 0;
    }
    if (stream->out.empty()) {
      if (stream->has_trailers && !stream->trailers_submitted) {
        *data_flags |= NGHTTP2_DATA_FLAG_EOF | NGHTTP2_DATA_FLAG_NO_END_STREAM;
        auto nva = MakeNvList(stream->pending_trailers);
        nghttp2_submit_trailer(session, stream_id, nva.data(), nva.size());
        stream->trailers_submitted = true;
      } else if (stream->eof_after_data) {
        *data_flags |= NGHTTP2_DATA_FLAG_EOF;
      }
    }
    return static_cast<ssize_t>(n);
  }
  if (stream->has_trailers && !stream->trailers_submitted) {
    *data_flags |= NGHTTP2_DATA_FLAG_EOF | NGHTTP2_DATA_FLAG_NO_END_STREAM;
    auto nva = MakeNvList(stream->pending_trailers);
    nghttp2_submit_trailer(session, stream_id, nva.data(), nva.size());
    stream->trailers_submitted = true;
    return 0;
  }
  if (stream->eof_after_data) {
    *data_flags |= NGHTTP2_DATA_FLAG_EOF;
    return 0;
  }
  return NGHTTP2_ERR_DEFERRED;
}

JSValue JsSessionCtor(JSContext* ctx, JSValueConst new_target, int argc, JSValueConst* argv) {
  bool is_server = argc > 0 && JS_ToBool(ctx, argv[0]) > 0;
  int32_t max_streams = kDefaultMaxConcurrentStreams;
  int32_t stream_window = kDefaultInitialStreamWindow;
  int32_t conn_window = kDefaultInitialConnWindow;

  if (argc > 1 && JS_IsObject(argv[1])) {
    auto read_opt = [&](const char* key, int32_t* out) {
      JSValue v = JS_GetPropertyStr(ctx, argv[1], key);
      if (!JS_IsUndefined(v) && !JS_IsNull(v)) {
        JS_ToInt32(ctx, out, v);
      }
      JS_FreeValue(ctx, v);
    };
    read_opt("maxConcurrentStreams", &max_streams);
    read_opt("initialStreamWindow", &stream_window);
    read_opt("initialConnWindow", &conn_window);
  }

  auto st = std::make_unique<H2Session>();
  st->ctx = ctx;
  st->is_server = is_server;
  st->events = JS_NewArray(ctx);

  nghttp2_session_callbacks* callbacks = nullptr;
  if (nghttp2_session_callbacks_new(&callbacks) != 0) {
    st->Close(JS_GetRuntime(ctx));
    return JS_ThrowInternalError(ctx, "nghttp2_session_callbacks_new failed");
  }
  nghttp2_session_callbacks_set_on_begin_headers_callback(callbacks, OnBeginHeaders);
  nghttp2_session_callbacks_set_on_header_callback(callbacks, OnHeader);
  nghttp2_session_callbacks_set_on_data_chunk_recv_callback(callbacks, OnDataChunkRecv);
  nghttp2_session_callbacks_set_on_frame_recv_callback(callbacks, OnFrameRecv);
  nghttp2_session_callbacks_set_on_frame_send_callback(callbacks, OnFrameSend);
  nghttp2_session_callbacks_set_on_stream_close_callback(callbacks, OnStreamClose);

  int rc = is_server ? nghttp2_session_server_new(&st->session, callbacks, st.get())
                     : nghttp2_session_client_new(&st->session, callbacks, st.get());
  nghttp2_session_callbacks_del(callbacks);
  if (rc != 0) {
    st->Close(JS_GetRuntime(ctx));
    return JS_ThrowInternalError(ctx, "nghttp2 session init failed: %s", nghttp2_strerror(rc));
  }

  std::vector<nghttp2_settings_entry> settings;
  if (is_server) {
    settings.push_back(
        {NGHTTP2_SETTINGS_MAX_CONCURRENT_STREAMS, static_cast<uint32_t>(max_streams)});
  } else {
    settings.push_back({NGHTTP2_SETTINGS_ENABLE_PUSH, 0});
  }
  settings.push_back({NGHTTP2_SETTINGS_INITIAL_WINDOW_SIZE, static_cast<uint32_t>(stream_window)});
  nghttp2_submit_settings(st->session, NGHTTP2_FLAG_NONE, settings.data(), settings.size());
  nghttp2_session_set_local_window_size(st->session, NGHTTP2_FLAG_NONE, 0, conn_window);

  JSValue proto = JS_GetPropertyStr(ctx, new_target, "prototype");
  if (JS_IsException(proto)) {
    st->Close(JS_GetRuntime(ctx));
    return JS_EXCEPTION;
  }
  JSValue obj = JS_NewObjectProtoClass(ctx, proto, g_h2_session_class_id);
  JS_FreeValue(ctx, proto);
  if (JS_IsException(obj)) {
    st->Close(JS_GetRuntime(ctx));
    return JS_EXCEPTION;
  }
  JS_SetOpaque(obj, st.release());
  return obj;
}

// recv(bytes) -> H2Event[]
JSValue JsRecv(JSContext* ctx, JSValueConst this_val, int argc, JSValueConst* argv) {
  H2Session* st = GetSession(ctx, this_val);
  if (st == nullptr || argc < 1) {
    return JS_EXCEPTION;
  }
  const uint8_t* data = nullptr;
  size_t len = 0;
  if (!DevToolsBytes(ctx, argv[0], &data, &len)) {
    return JS_EXCEPTION;
  }
  ssize_t consumed = nghttp2_session_mem_recv(st->session, data, len);
  if (consumed < 0) {
    return JS_ThrowInternalError(ctx, "nghttp2 recv failed: %s",
                                 nghttp2_strerror(static_cast<int>(consumed)));
  }
  JSValue taken = st->events;
  st->events = JS_NewArray(ctx);
  return taken;
}

// send() -> Uint8Array | null
JSValue JsSend(JSContext* ctx, JSValueConst this_val, int, JSValueConst*) {
  H2Session* st = GetSession(ctx, this_val);
  if (st == nullptr) {
    return JS_EXCEPTION;
  }
  std::string out;
  while (out.size() < kMaxSendBatchBytes) {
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
  }
  if (out.empty()) {
    return JS_NULL;
  }
  return JS_NewUint8ArrayCopy(ctx, reinterpret_cast<const uint8_t*>(out.data()), out.size());
}

// takeEvents() -> H2Event[]（拉取 recv/send 期间回调产生的事件，如 send 触发的 streamClose）
JSValue JsTakeEvents(JSContext* ctx, JSValueConst this_val, int, JSValueConst*) {
  auto* st = static_cast<H2Session*>(JS_GetOpaque2(ctx, this_val, g_h2_session_class_id));
  if (st == nullptr || JS_IsUndefined(st->events)) {
    return JS_NewArray(ctx);
  }
  JSValue taken = st->events;
  st->events = JS_NewArray(ctx);
  return taken;
}

// submitRequest(headers, endStream) -> streamId
JSValue JsSubmitRequest(JSContext* ctx, JSValueConst this_val, int argc, JSValueConst* argv) {
  H2Session* st = GetSession(ctx, this_val);
  if (st == nullptr || argc < 2) {
    return JS_EXCEPTION;
  }
  HeaderPairs pairs;
  if (!ReadHeaderPairs(ctx, argv[0], &pairs)) {
    return JS_EXCEPTION;
  }
  bool end_stream = JS_ToBool(ctx, argv[1]) > 0;
  auto nva = MakeNvList(pairs);

  auto holder = std::make_unique<Stream>();
  Stream* raw = holder.get();
  nghttp2_data_provider provider = {};
  provider.source.ptr = raw;
  provider.read_callback = DataReadCallback;

  int32_t stream_id = nghttp2_submit_request(st->session, nullptr, nva.data(), nva.size(),
                                             end_stream ? nullptr : &provider, raw);
  if (stream_id < 0) {
    return JS_ThrowInternalError(ctx, "submitRequest failed: %s", nghttp2_strerror(stream_id));
  }
  raw->id = stream_id;
  st->streams[stream_id] = std::move(holder);
  return JS_NewInt32(ctx, stream_id);
}

// submitResponse(streamId, headers, endStream) -> void
JSValue JsSubmitResponse(JSContext* ctx, JSValueConst this_val, int argc, JSValueConst* argv) {
  H2Session* st = GetSession(ctx, this_val);
  if (st == nullptr || argc < 3) {
    return JS_EXCEPTION;
  }
  int32_t stream_id = 0;
  if (JS_ToInt32(ctx, &stream_id, argv[0]) < 0) {
    return JS_EXCEPTION;
  }
  HeaderPairs pairs;
  if (!ReadHeaderPairs(ctx, argv[1], &pairs)) {
    return JS_EXCEPTION;
  }
  bool end_stream = JS_ToBool(ctx, argv[2]) > 0;
  auto it = st->streams.find(stream_id);
  if (it == st->streams.end()) {
    auto holder = std::make_unique<Stream>();
    holder->id = stream_id;
    it = st->streams.emplace(stream_id, std::move(holder)).first;
  }

  auto nva = MakeNvList(pairs);
  nghttp2_data_provider provider = {};
  provider.source.ptr = it->second.get();
  provider.read_callback = DataReadCallback;

  int rc = nghttp2_submit_response(st->session, stream_id, nva.data(), nva.size(),
                                   end_stream ? nullptr : &provider);
  if (rc != 0) {
    return JS_ThrowInternalError(ctx, "submitResponse failed: %s", nghttp2_strerror(rc));
  }
  return JS_UNDEFINED;
}

// submitData(streamId, bytes, endStream) -> boolean
JSValue JsSubmitData(JSContext* ctx, JSValueConst this_val, int argc, JSValueConst* argv) {
  H2Session* st = GetSession(ctx, this_val);
  if (st == nullptr || argc < 3) {
    return JS_EXCEPTION;
  }
  int32_t stream_id = 0;
  if (JS_ToInt32(ctx, &stream_id, argv[0]) < 0) {
    return JS_EXCEPTION;
  }
  const uint8_t* data = nullptr;
  size_t len = 0;
  if (!DevToolsBytes(ctx, argv[1], &data, &len)) {
    return JS_EXCEPTION;
  }
  bool end_stream = JS_ToBool(ctx, argv[2]) > 0;
  auto it = st->streams.find(stream_id);
  if (it == st->streams.end()) {
    return JS_NewBool(ctx, false);
  }
  Stream* stream = it->second.get();
  if (len > 0) {
    stream->out.emplace_back(reinterpret_cast<const char*>(data), len);
  }
  if (end_stream) {
    stream->eof_after_data = true;
  }
  int rc = nghttp2_session_resume_data(st->session, stream_id);
  if (rc < 0 && rc != NGHTTP2_ERR_INVALID_ARGUMENT) {
    return JS_ThrowInternalError(ctx, "submitData failed: %s", nghttp2_strerror(rc));
  }
  return JS_NewBool(ctx, true);
}

// submitTrailers(streamId, headers) -> void（在已排队的 DATA 之后由 ReadCallback 提交）
JSValue JsSubmitTrailers(JSContext* ctx, JSValueConst this_val, int argc, JSValueConst* argv) {
  H2Session* st = GetSession(ctx, this_val);
  if (st == nullptr || argc < 2) {
    return JS_EXCEPTION;
  }
  int32_t stream_id = 0;
  if (JS_ToInt32(ctx, &stream_id, argv[0]) < 0) {
    return JS_EXCEPTION;
  }
  HeaderPairs pairs;
  if (!ReadHeaderPairs(ctx, argv[1], &pairs)) {
    return JS_EXCEPTION;
  }
  auto it = st->streams.find(stream_id);
  if (it == st->streams.end()) {
    return JS_ThrowInternalError(ctx, "submitTrailers failed: stream closed");
  }
  Stream* stream = it->second.get();
  stream->pending_trailers = std::move(pairs);
  stream->has_trailers = true;
  // 若流正处于 deferred 状态则唤醒；若流已就绪（尚有待发 DATA），DataReadCallback 会在排空后提交
  // trailers。
  int rc = nghttp2_session_resume_data(st->session, stream_id);
  if (rc < 0 && rc != NGHTTP2_ERR_INVALID_ARGUMENT) {
    return JS_ThrowInternalError(ctx, "submitTrailers failed: %s", nghttp2_strerror(rc));
  }
  return JS_UNDEFINED;
}

// rstStream(streamId, errorCode?) -> void
JSValue JsRstStream(JSContext* ctx, JSValueConst this_val, int argc, JSValueConst* argv) {
  H2Session* st = GetSession(ctx, this_val);
  if (st == nullptr || argc < 1) {
    return JS_EXCEPTION;
  }
  int32_t stream_id = 0;
  int32_t code = NGHTTP2_CANCEL;
  if (JS_ToInt32(ctx, &stream_id, argv[0]) < 0) {
    return JS_EXCEPTION;
  }
  if (argc > 1 && !JS_IsUndefined(argv[1]) && JS_ToInt32(ctx, &code, argv[1]) < 0) {
    return JS_EXCEPTION;
  }
  nghttp2_submit_rst_stream(st->session, NGHTTP2_FLAG_NONE, stream_id, static_cast<uint32_t>(code));
  return JS_UNDEFINED;
}

// goaway(errorCode?) -> void
JSValue JsGoaway(JSContext* ctx, JSValueConst this_val, int argc, JSValueConst* argv) {
  H2Session* st = GetSession(ctx, this_val);
  if (st == nullptr) {
    return JS_EXCEPTION;
  }
  int32_t code = NGHTTP2_NO_ERROR;
  if (argc > 0 && !JS_IsUndefined(argv[0]) && JS_ToInt32(ctx, &code, argv[0]) < 0) {
    return JS_EXCEPTION;
  }
  nghttp2_submit_goaway(st->session, NGHTTP2_FLAG_NONE,
                        nghttp2_session_get_last_proc_stream_id(st->session),
                        static_cast<uint32_t>(code), nullptr, 0);
  return JS_UNDEFINED;
}

JSValue JsWantsRead(JSContext* ctx, JSValueConst this_val, int, JSValueConst*) {
  auto* st = static_cast<H2Session*>(JS_GetOpaque2(ctx, this_val, g_h2_session_class_id));
  if (st == nullptr || st->session == nullptr) {
    return JS_NewBool(ctx, false);
  }
  return JS_NewBool(ctx, nghttp2_session_want_read(st->session) != 0);
}

JSValue JsWantsWrite(JSContext* ctx, JSValueConst this_val, int, JSValueConst*) {
  auto* st = static_cast<H2Session*>(JS_GetOpaque2(ctx, this_val, g_h2_session_class_id));
  if (st == nullptr || st->session == nullptr) {
    return JS_NewBool(ctx, false);
  }
  return JS_NewBool(ctx, nghttp2_session_want_write(st->session) != 0);
}

JSValue JsClose(JSContext* ctx, JSValueConst this_val, int, JSValueConst*) {
  auto* st = static_cast<H2Session*>(JS_GetOpaque2(ctx, this_val, g_h2_session_class_id));
  if (st != nullptr) {
    st->Close(JS_GetRuntime(ctx));
  }
  return JS_UNDEFINED;
}

const JSCFunctionListEntry kSessionProtoFuncs[] = {
    JS_CFUNC_DEF("recv", 1, JsRecv),
    JS_CFUNC_DEF("send", 0, JsSend),
    JS_CFUNC_DEF("takeEvents", 0, JsTakeEvents),
    JS_CFUNC_DEF("submitRequest", 2, JsSubmitRequest),
    JS_CFUNC_DEF("submitResponse", 3, JsSubmitResponse),
    JS_CFUNC_DEF("submitData", 3, JsSubmitData),
    JS_CFUNC_DEF("submitTrailers", 2, JsSubmitTrailers),
    JS_CFUNC_DEF("rstStream", 2, JsRstStream),
    JS_CFUNC_DEF("goaway", 1, JsGoaway),
    JS_CFUNC_DEF("wantsRead", 0, JsWantsRead),
    JS_CFUNC_DEF("wantsWrite", 0, JsWantsWrite),
    JS_CFUNC_DEF("close", 0, JsClose),
};

int H2Init(JSContext* ctx, JSModuleDef* m) {
  JSRuntime* rt = JS_GetRuntime(ctx);
  if (g_h2_session_class_id == 0) {
    JS_NewClassID(rt, &g_h2_session_class_id);
  }
  if (!JS_IsRegisteredClass(rt, g_h2_session_class_id)) {
    JS_NewClass(rt, g_h2_session_class_id, &kH2SessionClassDef);
  }
  JSValue proto = JS_NewObject(ctx);
  JS_SetPropertyFunctionList(
      ctx, proto, kSessionProtoFuncs,
      static_cast<int>(sizeof(kSessionProtoFuncs) / sizeof(kSessionProtoFuncs[0])));
  JS_SetClassProto(ctx, g_h2_session_class_id, proto);

  JSValue ctor = JS_NewCFunction2(ctx, JsSessionCtor, "Http2Session", 2, JS_CFUNC_constructor, 0);
  JS_SetConstructor(ctx, ctor, proto);
  JS_SetModuleExport(ctx, m, "Http2Session", ctor);
  return 0;
}

}  // namespace

extern "C" JSModuleDef* devtools_init_h2(JSContext* ctx, const char* module_name) {
  JSModuleDef* m = JS_NewCModule(ctx, module_name, H2Init);
  if (m == nullptr) {
    return nullptr;
  }
  JS_AddModuleExport(ctx, m, "Http2Session");
  return m;
}
