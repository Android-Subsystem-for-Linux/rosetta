#include "grpc/h2_server.hpp"

#include <errno.h>
#include <nghttp2/nghttp2.h>
#include <poll.h>
#include <sys/socket.h>
#include <unistd.h>

#include <algorithm>
#include <atomic>
#include <condition_variable>
#include <cstring>
#include <deque>
#include <mutex>
#include <string>
#include <thread>
#include <unordered_map>
#include <vector>

#include "platform/fd.hpp"
#include "platform/net.hpp"

namespace rose::grpc {

namespace {

constexpr const char* kAttachPath = "/rosetta.runsc.RunscEdge/Attach";
constexpr const char* kTokenHeader = "x-rosetta-token";
constexpr int32_t kInitialStreamWindow = 1024 * 1024;
constexpr int32_t kInitialConnWindow = 4 * 1024 * 1024;
constexpr size_t kMaxGrpcMessageBytes = 32 * 1024 * 1024;

nghttp2_nv MakeNv(std::string_view name, std::string_view value) {
  return {
      const_cast<uint8_t*>(reinterpret_cast<const uint8_t*>(name.data())),
      const_cast<uint8_t*>(reinterpret_cast<const uint8_t*>(value.data())),
      name.size(),
      value.size(),
      NGHTTP2_NV_FLAG_NONE,
  };
}

}  // namespace

std::string EncodeGrpcMessage(std::string_view message) {
  static constexpr char kHex[] = "0123456789ABCDEF";
  std::string out;
  out.reserve(message.size());
  for (unsigned char c : message) {
    if (c >= 0x20 && c <= 0x7E && c != '%') {
      out.push_back(static_cast<char>(c));
    } else {
      out.push_back('%');
      out.push_back(kHex[(c >> 4) & 0x0F]);
      out.push_back(kHex[c & 0x0F]);
    }
  }
  return out;
}

namespace {

class Connection : public std::enable_shared_from_this<Connection> {
 public:
  class Stream : public AttachStream {
   public:
    Stream(std::weak_ptr<Connection> conn, int32_t stream_id)
        : conn_(std::move(conn)), stream_id_(stream_id), cancel_(platform::CancelToken::Create()) {}

    const std::vector<std::string>& tokens() const override {
      return tokens_;
    }
    std::shared_ptr<platform::CancelToken> cancel_token() const override {
      return cancel_;
    }

    bool Recv(rosetta::runsc::UpFrame* frame, std::string* error) override {
      uint8_t hdr[5]{};
      if (!ReadExact(hdr, 5, /*allow_clean_eof=*/true, error)) {
        return false;
      }
      if (hdr[0] != 0) {
        if (error != nullptr) {
          *error = "compressed gRPC frames are not supported";
        }
        return false;
      }
      uint32_t len = (static_cast<uint32_t>(hdr[1]) << 24) | (static_cast<uint32_t>(hdr[2]) << 16) |
                     (static_cast<uint32_t>(hdr[3]) << 8) | static_cast<uint32_t>(hdr[4]);
      if (len > kMaxGrpcMessageBytes) {
        if (error != nullptr) {
          *error = "gRPC message exceeds maximum length";
        }
        return false;
      }
      std::string payload(len, '\0');
      if (len > 0 && !ReadExact(reinterpret_cast<uint8_t*>(payload.data()), len,
                                /*allow_clean_eof=*/false, error)) {
        return false;
      }
      if (!frame->ParseFromArray(payload.data(), static_cast<int>(payload.size()))) {
        if (error != nullptr) {
          *error = "failed to parse UpFrame protobuf";
        }
        return false;
      }
      return true;
    }

    bool Send(const rosetta::runsc::DownFrame& frame, std::string* error) override {
      std::string payload;
      if (!frame.SerializeToString(&payload)) {
        if (error != nullptr) {
          *error = "failed to serialize DownFrame protobuf";
        }
        return false;
      }
      uint32_t len = static_cast<uint32_t>(payload.size());
      uint8_t hdr[5]{
          0,
          static_cast<uint8_t>((len >> 24) & 0xFF),
          static_cast<uint8_t>((len >> 16) & 0xFF),
          static_cast<uint8_t>((len >> 8) & 0xFF),
          static_cast<uint8_t>(len & 0xFF),
      };
      {
        std::lock_guard<std::mutex> lk(mu_);
        if (closed_ || finish_requested_) {
          if (error != nullptr) {
            *error = transport_error_.empty() ? "stream closed" : transport_error_;
          }
          return false;
        }
        send_headers_requested_ = true;
        send_buf_.insert(send_buf_.end(), reinterpret_cast<const char*>(hdr),
                         reinterpret_cast<const char*>(hdr) + 5);
        send_buf_.insert(send_buf_.end(), payload.begin(), payload.end());
      }
      if (auto c = conn_.lock()) {
        c->Wake();
      }
      return true;
    }

    void Finish(const Status& status) {
      {
        std::lock_guard<std::mutex> lk(mu_);
        if (finish_requested_) {
          return;
        }
        finish_requested_ = true;
        final_status_ = status;
      }
      if (auto c = conn_.lock()) {
        c->Wake();
      }
      // Wait briefly for nghttp2 loop to flush response + trailers before returning.
      std::unique_lock<std::mutex> lk(mu_);
      cv_.wait_for(lk, std::chrono::seconds(5), [&]() { return closed_ || trailers_submitted_; });
    }

    std::string method_;
    std::string path_;
    std::vector<std::string> tokens_;

    std::weak_ptr<Connection> conn_;
    int32_t stream_id_ = -1;
    std::shared_ptr<platform::CancelToken> cancel_;

    std::mutex mu_;
    std::condition_variable cv_;
    std::deque<char> recv_buf_;
    size_t consumed_pending_ = 0;
    bool recv_eof_ = false;
    std::deque<char> send_buf_;
    bool send_headers_requested_ = false;
    bool headers_submitted_ = false;
    bool finish_requested_ = false;
    bool trailers_submitted_ = false;
    bool closed_ = false;
    Status final_status_;
    std::string transport_error_;
    std::thread worker_;

   private:
    bool ReadExact(uint8_t* dst, size_t n, bool allow_clean_eof, std::string* error) {
      size_t got = 0;
      bool need_window = false;
      while (got < n) {
        std::unique_lock<std::mutex> lk(mu_);
        cv_.wait(lk, [&]() { return !recv_buf_.empty() || recv_eof_ || closed_; });
        if (recv_buf_.empty()) {
          if (error != nullptr) {
            if (!transport_error_.empty()) {
              *error = transport_error_;
            } else if (allow_clean_eof && got == 0 && recv_eof_) {
              *error = "EOF";
            } else {
              *error = "unexpected EOF";
            }
          }
          return false;
        }
        size_t take = std::min(n - got, recv_buf_.size());
        for (size_t i = 0; i < take; ++i) {
          dst[got + i] = static_cast<uint8_t>(recv_buf_.front());
          recv_buf_.pop_front();
        }
        got += take;
        consumed_pending_ += take;
        need_window = consumed_pending_ >= 65536;
      }
      if (need_window) {
        if (auto c = conn_.lock()) {
          c->Wake();
        }
      }
      return true;
    }
  };

  Connection(platform::UniqueFd fd, AttachHandler handler)
      : fd_(std::move(fd)), handler_(std::move(handler)) {}

  ~Connection() {
    Abort();
    if (io_thread_.joinable()) {
      io_thread_.join();
    }
    for (auto& st : finished_streams_) {
      if (st->worker_.joinable()) {
        st->worker_.join();
      }
    }
    if (session_ != nullptr) {
      nghttp2_session_del(session_);
    }
  }

  bool Start() {
    platform::SetNonBlocking(fd_.get(), true);
    int wake[2]{-1, -1};
    if (::pipe(wake) != 0) {
      return false;
    }
    platform::SetCloexec(wake[0]);
    platform::SetCloexec(wake[1]);
    platform::SetNonBlocking(wake[0], true);
    platform::SetNonBlocking(wake[1], true);
    wake_r_.Reset(wake[0]);
    wake_w_.Reset(wake[1]);

    nghttp2_session_callbacks* cbs = nullptr;
    if (nghttp2_session_callbacks_new(&cbs) != 0) {
      return false;
    }
    nghttp2_session_callbacks_set_on_begin_headers_callback(cbs, &Connection::OnBeginHeaders);
    nghttp2_session_callbacks_set_on_header_callback(cbs, &Connection::OnHeader);
    nghttp2_session_callbacks_set_on_frame_recv_callback(cbs, &Connection::OnFrameRecv);
    nghttp2_session_callbacks_set_on_frame_send_callback(cbs, &Connection::OnFrameSend);
    nghttp2_session_callbacks_set_on_data_chunk_recv_callback(cbs, &Connection::OnDataChunkRecv);
    nghttp2_session_callbacks_set_on_stream_close_callback(cbs, &Connection::OnStreamClose);

    nghttp2_option* opt = nullptr;
    nghttp2_option_new(&opt);
    nghttp2_option_set_no_auto_window_update(opt, 1);

    int rc = nghttp2_session_server_new2(&session_, cbs, this, opt);
    nghttp2_option_del(opt);
    nghttp2_session_callbacks_del(cbs);
    if (rc != 0) {
      return false;
    }

    nghttp2_settings_entry iv[] = {
        {NGHTTP2_SETTINGS_MAX_CONCURRENT_STREAMS, 128},
        {NGHTTP2_SETTINGS_INITIAL_WINDOW_SIZE, kInitialStreamWindow},
    };
    nghttp2_submit_settings(session_, NGHTTP2_FLAG_NONE, iv, 2);
    nghttp2_session_set_local_window_size(session_, NGHTTP2_FLAG_NONE, 0, kInitialConnWindow);

    io_thread_ = std::thread([this]() { RunLoop(); });
    return true;
  }

  void GracefulShutdown() {
    graceful_.store(true, std::memory_order_release);
    Wake();
  }

  void Abort() {
    abort_.store(true, std::memory_order_release);
    Wake();
  }

  void Join() {
    if (io_thread_.joinable()) {
      io_thread_.join();
    }
    for (auto& st : finished_streams_) {
      if (st->worker_.joinable()) {
        st->worker_.join();
      }
    }
    finished_streams_.clear();
  }

  void Wake() {
    if (!wake_w_) {
      return;
    }
    char b = 1;
    ssize_t ignored = ::write(wake_w_.get(), &b, 1);
    (void)ignored;
  }

 private:
  static int OnBeginHeaders(nghttp2_session*, const nghttp2_frame* frame, void* user_data) {
    if (frame->hd.type != NGHTTP2_HEADERS || frame->headers.cat != NGHTTP2_HCAT_REQUEST) {
      return 0;
    }
    auto* self = static_cast<Connection*>(user_data);
    auto st = std::make_shared<Stream>(self->weak_from_this(), frame->hd.stream_id);
    self->streams_[frame->hd.stream_id] = st;
    return 0;
  }

  static int OnHeader(nghttp2_session*, const nghttp2_frame* frame, const uint8_t* name,
                      size_t namelen, const uint8_t* value, size_t valuelen, uint8_t,
                      void* user_data) {
    if (frame->hd.type != NGHTTP2_HEADERS || frame->headers.cat != NGHTTP2_HCAT_REQUEST) {
      return 0;
    }
    auto* self = static_cast<Connection*>(user_data);
    auto it = self->streams_.find(frame->hd.stream_id);
    if (it == self->streams_.end()) {
      return 0;
    }
    std::string_view k(reinterpret_cast<const char*>(name), namelen);
    std::string v(reinterpret_cast<const char*>(value), valuelen);
    if (k == ":method") {
      it->second->method_ = std::move(v);
    } else if (k == ":path") {
      it->second->path_ = std::move(v);
    } else if (k == kTokenHeader) {
      it->second->tokens_.push_back(std::move(v));
    }
    return 0;
  }

  static int OnFrameRecv(nghttp2_session* session, const nghttp2_frame* frame, void* user_data) {
    auto* self = static_cast<Connection*>(user_data);
    auto it = self->streams_.find(frame->hd.stream_id);
    if (it == self->streams_.end()) {
      return 0;
    }
    auto st = it->second;
    if (frame->hd.type == NGHTTP2_HEADERS && frame->headers.cat == NGHTTP2_HCAT_REQUEST) {
      if ((frame->hd.flags & NGHTTP2_FLAG_END_STREAM) != 0) {
        std::lock_guard<std::mutex> lk(st->mu_);
        st->recv_eof_ = true;
        st->cv_.notify_all();
      }
      if (st->method_ != "POST" || st->path_ != kAttachPath) {
        std::string code_str = std::to_string(static_cast<int>(StatusCode::kUnimplemented));
        std::string msg = EncodeGrpcMessage("unknown method");
        nghttp2_nv hdrs[] = {
            MakeNv(":status", "200"),
            MakeNv("content-type", "application/grpc"),
            MakeNv("grpc-status", code_str),
            MakeNv("grpc-message", msg),
        };
        nghttp2_submit_response(session, st->stream_id_, hdrs, 4, nullptr);
        return 0;
      }
      auto handler = self->handler_;
      st->worker_ = std::thread([st, handler]() {
        Status status = handler(*st);
        st->Finish(status);
      });
    } else if (frame->hd.type == NGHTTP2_DATA && (frame->hd.flags & NGHTTP2_FLAG_END_STREAM) != 0) {
      std::lock_guard<std::mutex> lk(st->mu_);
      st->recv_eof_ = true;
      st->cv_.notify_all();
    }
    return 0;
  }

  static int OnFrameSend(nghttp2_session* session, const nghttp2_frame* frame, void* user_data) {
    if (frame->hd.type == NGHTTP2_HEADERS && (frame->hd.flags & NGHTTP2_FLAG_END_STREAM) != 0) {
      auto* self = static_cast<Connection*>(user_data);
      auto it = self->streams_.find(frame->hd.stream_id);
      if (it != self->streams_.end()) {
        std::lock_guard<std::mutex> lk(it->second->mu_);
        if (!it->second->recv_eof_) {
          // RFC 9113 §8.1: tell client to stop sending after a complete gRPC error/trailers
          // response.
          nghttp2_submit_rst_stream(session, NGHTTP2_FLAG_NONE, frame->hd.stream_id,
                                    NGHTTP2_NO_ERROR);
        }
      }
    }
    return 0;
  }

  static int OnDataChunkRecv(nghttp2_session*, uint8_t, int32_t stream_id, const uint8_t* data,
                             size_t len, void* user_data) {
    auto* self = static_cast<Connection*>(user_data);
    auto it = self->streams_.find(stream_id);
    if (it == self->streams_.end()) {
      return 0;
    }
    auto& st = it->second;
    std::lock_guard<std::mutex> lk(st->mu_);
    st->recv_buf_.insert(st->recv_buf_.end(), reinterpret_cast<const char*>(data),
                         reinterpret_cast<const char*>(data) + len);
    st->cv_.notify_all();
    return 0;
  }

  static int OnStreamClose(nghttp2_session*, int32_t stream_id, uint32_t error_code,
                           void* user_data) {
    auto* self = static_cast<Connection*>(user_data);
    auto it = self->streams_.find(stream_id);
    if (it == self->streams_.end()) {
      return 0;
    }
    auto st = it->second;
    self->streams_.erase(it);
    {
      std::lock_guard<std::mutex> lk(st->mu_);
      st->closed_ = true;
      st->recv_eof_ = true;
      if (error_code != NGHTTP2_NO_ERROR && st->transport_error_.empty()) {
        st->transport_error_ = "stream reset: " + std::to_string(error_code);
      }
      st->cv_.notify_all();
    }
    st->cancel_->Cancel();
    self->finished_streams_.push_back(std::move(st));
    return 0;
  }

  static ssize_t DataReadCallback(nghttp2_session* session, int32_t stream_id, uint8_t* buf,
                                  size_t length, uint32_t* data_flags, nghttp2_data_source* source,
                                  void*) {
    auto* st = static_cast<Stream*>(source->ptr);
    std::lock_guard<std::mutex> lk(st->mu_);
    if (!st->send_buf_.empty()) {
      size_t n = std::min(length, st->send_buf_.size());
      for (size_t i = 0; i < n; ++i) {
        buf[i] = static_cast<uint8_t>(st->send_buf_.front());
        st->send_buf_.pop_front();
      }
      return static_cast<ssize_t>(n);
    }
    if (st->finish_requested_) {
      *data_flags |= NGHTTP2_DATA_FLAG_EOF | NGHTTP2_DATA_FLAG_NO_END_STREAM;
      std::string code_str = std::to_string(static_cast<int>(st->final_status_.code));
      std::string msg = EncodeGrpcMessage(st->final_status_.message);
      std::vector<nghttp2_nv> trailers;
      trailers.push_back(MakeNv("grpc-status", code_str));
      if (!msg.empty()) {
        trailers.push_back(MakeNv("grpc-message", msg));
      }
      nghttp2_submit_trailer(session, stream_id, trailers.data(), trailers.size());
      st->trailers_submitted_ = true;
      st->cv_.notify_all();
      return 0;
    }
    return NGHTTP2_ERR_DEFERRED;
  }

  void DriveStreams() {
    if (graceful_.load(std::memory_order_acquire) && !goaway_sent_) {
      nghttp2_submit_goaway(session_, NGHTTP2_FLAG_NONE,
                            nghttp2_session_get_last_proc_stream_id(session_), NGHTTP2_NO_ERROR,
                            nullptr, 0);
      goaway_sent_ = true;
    }
    for (auto& [sid, st] : streams_) {
      bool submit_trailers_only = false;
      bool submit_headers = false;
      bool resume = false;
      size_t consumed = 0;
      Status status_copy;
      {
        std::lock_guard<std::mutex> lk(st->mu_);
        consumed = st->consumed_pending_;
        st->consumed_pending_ = 0;
        if (!st->headers_submitted_) {
          if (st->finish_requested_ && st->send_buf_.empty()) {
            st->headers_submitted_ = true;
            st->trailers_submitted_ = true;
            status_copy = st->final_status_;
            submit_trailers_only = true;
            st->cv_.notify_all();
          } else if (st->send_headers_requested_ || st->finish_requested_) {
            st->headers_submitted_ = true;
            submit_headers = true;
          }
        } else if (!st->trailers_submitted_ && (!st->send_buf_.empty() || st->finish_requested_)) {
          resume = true;
        }
      }
      if (consumed > 0) {
        nghttp2_session_consume(session_, sid, consumed);
      }
      if (submit_trailers_only) {
        std::string code_str = std::to_string(static_cast<int>(status_copy.code));
        std::string msg = EncodeGrpcMessage(status_copy.message);
        std::vector<nghttp2_nv> hdrs;
        hdrs.push_back(MakeNv(":status", "200"));
        hdrs.push_back(MakeNv("content-type", "application/grpc"));
        hdrs.push_back(MakeNv("grpc-status", code_str));
        if (!msg.empty()) {
          hdrs.push_back(MakeNv("grpc-message", msg));
        }
        nghttp2_submit_response(session_, sid, hdrs.data(), hdrs.size(), nullptr);
      } else if (submit_headers) {
        nghttp2_nv hdrs[] = {
            MakeNv(":status", "200"),
            MakeNv("content-type", "application/grpc"),
        };
        nghttp2_data_provider prd{};
        prd.source.ptr = st.get();
        prd.read_callback = &Connection::DataReadCallback;
        nghttp2_submit_response(session_, sid, hdrs, 2, &prd);
      } else if (resume) {
        nghttp2_session_resume_data(session_, sid);
      }
    }
  }

  void DrainWakePipe() {
    char buf[64];
    while (::read(wake_r_.get(), buf, sizeof(buf)) > 0) {
    }
  }

  bool FlushOutbound() {
    while (true) {
      if (out_offset_ < out_buf_.size()) {
        ssize_t n = ::send(fd_.get(), out_buf_.data() + out_offset_, out_buf_.size() - out_offset_,
                           MSG_NOSIGNAL);
        if (n > 0) {
          out_offset_ += static_cast<size_t>(n);
          if (out_offset_ == out_buf_.size()) {
            out_buf_.clear();
            out_offset_ = 0;
          }
          continue;
        }
        if (n < 0 && errno == EINTR) {
          continue;
        }
        if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
          return true;
        }
        return false;
      }
      const uint8_t* data = nullptr;
      ssize_t len = nghttp2_session_mem_send(session_, &data);
      if (len < 0) {
        return false;
      }
      if (len == 0) {
        return true;
      }
      out_buf_.assign(reinterpret_cast<const char*>(data), static_cast<size_t>(len));
      out_offset_ = 0;
    }
  }

  void RunLoop() {
    while (!abort_.load(std::memory_order_acquire)) {
      DriveStreams();
      if (!FlushOutbound()) {
        break;
      }
      if (graceful_.load(std::memory_order_acquire) && out_offset_ == out_buf_.size() &&
          !nghttp2_session_want_write(session_)) {
        bool all_done = true;
        for (const auto& [_, st] : streams_) {
          std::lock_guard<std::mutex> lk(st->mu_);
          if (!st->trailers_submitted_) {
            all_done = false;
            break;
          }
        }
        if (all_done) {
          break;
        }
      }
      if (!nghttp2_session_want_read(session_) && !nghttp2_session_want_write(session_) &&
          out_offset_ == out_buf_.size()) {
        break;
      }

      struct pollfd pfds[2]{};
      pfds[0].fd = fd_.get();
      pfds[0].events = POLLIN;
      if (out_offset_ < out_buf_.size() || nghttp2_session_want_write(session_)) {
        pfds[0].events |= POLLOUT;
      }
      pfds[1].fd = wake_r_.get();
      pfds[1].events = POLLIN;

      int ready = ::poll(pfds, 2, -1);
      if (ready < 0) {
        if (errno == EINTR) {
          continue;
        }
        break;
      }
      if ((pfds[1].revents & POLLIN) != 0) {
        DrainWakePipe();
      }
      if ((pfds[0].revents & (POLLIN | POLLHUP | POLLERR)) != 0) {
        uint8_t buf[32768];
        bool ok = true;
        while (true) {
          ssize_t n = ::recv(fd_.get(), buf, sizeof(buf), 0);
          if (n > 0) {
            ssize_t consumed = nghttp2_session_mem_recv(session_, buf, static_cast<size_t>(n));
            if (consumed < 0) {
              ok = false;
              break;
            }
            continue;
          }
          if (n == 0) {
            ok = false;
            break;
          }
          if (errno == EINTR) {
            continue;
          }
          if (errno == EAGAIN || errno == EWOULDBLOCK) {
            break;
          }
          ok = false;
          break;
        }
        if (!ok) {
          break;
        }
      }
    }

    for (auto& [_, st] : streams_) {
      {
        std::lock_guard<std::mutex> lk(st->mu_);
        st->closed_ = true;
        st->recv_eof_ = true;
        if (st->transport_error_.empty()) {
          st->transport_error_ = "EOF";
        }
        st->cv_.notify_all();
      }
      st->cancel_->Cancel();
      finished_streams_.push_back(st);
    }
    streams_.clear();
    fd_.Reset();
  }

  platform::UniqueFd fd_;
  platform::UniqueFd wake_r_;
  platform::UniqueFd wake_w_;
  AttachHandler handler_;
  nghttp2_session* session_ = nullptr;
  std::atomic<bool> graceful_{false};
  std::atomic<bool> abort_{false};
  bool goaway_sent_ = false;
  std::unordered_map<int32_t, std::shared_ptr<Stream>> streams_;
  std::vector<std::shared_ptr<Stream>> finished_streams_;
  std::string out_buf_;
  size_t out_offset_ = 0;
  std::thread io_thread_;
};

}  // namespace

struct Server::Impl {
  platform::UniqueFd listen_fd;
  uint16_t bound_port = 0;
  std::shared_ptr<platform::CancelToken> accept_cancel;
  AttachHandler handler;
  std::thread accept_thread;
  std::mutex conn_mu;
  std::vector<std::shared_ptr<Connection>> conns;
  bool stopped = false;

  void AcceptLoop() {
    while (!accept_cancel->IsCancelled()) {
      bool cancelled = false;
      std::string err;
      auto client = platform::AcceptSocket(listen_fd.get(), accept_cancel, &cancelled, &err);
      if (!client) {
        if (cancelled || accept_cancel->IsCancelled()) {
          break;
        }
        continue;
      }
      auto conn = std::make_shared<Connection>(std::move(client), handler);
      if (conn->Start()) {
        std::lock_guard<std::mutex> lk(conn_mu);
        conns.push_back(std::move(conn));
      }
    }
  }
};

Server::Server() : impl_(std::make_unique<Impl>()) {}

Server::~Server() {
  Stop();
}

bool Server::Start(uint16_t port, AttachHandler handler, std::string* error) {
  impl_->listen_fd = platform::ListenTcp("127.0.0.1", port, &impl_->bound_port, nullptr, error);
  if (!impl_->listen_fd) {
    return false;
  }
  impl_->handler = std::move(handler);
  impl_->accept_cancel = platform::CancelToken::Create();
  impl_->accept_thread = std::thread([this]() { impl_->AcceptLoop(); });
  return true;
}

uint16_t Server::bound_port() const {
  return impl_->bound_port;
}

void Server::GracefulStop() {
  if (impl_->stopped) {
    return;
  }
  impl_->stopped = true;
  if (impl_->accept_cancel) {
    impl_->accept_cancel->Cancel();
  }
  impl_->listen_fd.Reset();
  if (impl_->accept_thread.joinable()) {
    impl_->accept_thread.join();
  }
  std::vector<std::shared_ptr<Connection>> conns;
  {
    std::lock_guard<std::mutex> lk(impl_->conn_mu);
    conns.swap(impl_->conns);
  }
  for (auto& c : conns) {
    c->GracefulShutdown();
  }
  for (auto& c : conns) {
    c->Join();
  }
}

void Server::Stop() {
  if (impl_->stopped) {
    return;
  }
  impl_->stopped = true;
  if (impl_->accept_cancel) {
    impl_->accept_cancel->Cancel();
  }
  impl_->listen_fd.Reset();
  if (impl_->accept_thread.joinable()) {
    impl_->accept_thread.join();
  }
  std::vector<std::shared_ptr<Connection>> conns;
  {
    std::lock_guard<std::mutex> lk(impl_->conn_mu);
    conns.swap(impl_->conns);
  }
  for (auto& c : conns) {
    c->Abort();
  }
  for (auto& c : conns) {
    c->Join();
  }
}

}  // namespace rose::grpc
