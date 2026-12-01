#include "http/h2_client.hpp"

#include <errno.h>
#include <nghttp2/nghttp2.h>
#include <poll.h>
#include <sys/socket.h>
#include <unistd.h>

#include <algorithm>
#include <atomic>
#include <chrono>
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

namespace rose::http {

namespace {

constexpr size_t kMaxBufferBytes = 2 * 1024 * 1024;
constexpr int32_t kInitialStreamWindow = 1024 * 1024;
constexpr int32_t kInitialConnWindow = 4 * 1024 * 1024;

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

class H2ConnectPool::Connection : public std::enable_shared_from_this<Connection> {
 public:
  struct StreamState : public H2ConnectStream {
    std::weak_ptr<Connection> conn;
    int32_t stream_id = -1;
    std::string authority;

    std::mutex mu;
    std::condition_variable cv;
    bool headers_received = false;
    int status = 0;
    std::deque<char> recv_buf;
    size_t consumed_pending = 0;
    bool recv_eof = false;
    std::deque<char> send_buf;
    bool send_eof = false;
    bool closed = false;
    bool reset_requested = false;
    std::string error;

    int status_code() const override {
      return status;
    }

    ssize_t Read(void* buf, size_t cap, const std::shared_ptr<platform::CancelToken>& cancel,
                 std::string* err) override {
      if (cap == 0) {
        return 0;
      }
      platform::CancelToken::Registration reg;
      if (cancel) {
        reg = cancel->OnCancel([this]() {
          std::lock_guard<std::mutex> lk(mu);
          cv.notify_all();
        });
      }
      size_t copied = 0;
      bool need_window_update = false;
      {
        std::unique_lock<std::mutex> lk(mu);
        cv.wait(lk, [&]() {
          return !recv_buf.empty() || recv_eof || closed || (cancel && cancel->IsCancelled());
        });
        if (cancel && cancel->IsCancelled()) {
          if (err != nullptr) {
            *err = "cancelled";
          }
          return -1;
        }
        if (recv_buf.empty()) {
          if (!error.empty()) {
            if (err != nullptr) {
              *err = error;
            }
            return -1;
          }
          return 0;
        }
        copied = std::min(cap, recv_buf.size());
        auto* out = static_cast<char*>(buf);
        for (size_t i = 0; i < copied; ++i) {
          out[i] = recv_buf.front();
          recv_buf.pop_front();
        }
        consumed_pending += copied;
        need_window_update = consumed_pending >= 65536;
      }
      if (need_window_update) {
        if (auto c = conn.lock()) {
          c->Wake();
        }
      }
      return static_cast<ssize_t>(copied);
    }

    bool WriteAll(const void* buf, size_t len, const std::shared_ptr<platform::CancelToken>& cancel,
                  std::string* err) override {
      const auto* ptr = static_cast<const char*>(buf);
      size_t offset = 0;
      platform::CancelToken::Registration reg;
      if (cancel) {
        reg = cancel->OnCancel([this]() {
          std::lock_guard<std::mutex> lk(mu);
          cv.notify_all();
        });
      }
      while (offset < len) {
        {
          std::unique_lock<std::mutex> lk(mu);
          cv.wait(lk, [&]() {
            return send_buf.size() < kMaxBufferBytes || closed || send_eof ||
                   (cancel && cancel->IsCancelled());
          });
          if (cancel && cancel->IsCancelled()) {
            if (err != nullptr) {
              *err = "cancelled";
            }
            return false;
          }
          if (closed || send_eof) {
            if (err != nullptr) {
              *err = error.empty() ? "stream closed" : error;
            }
            return false;
          }
          size_t room = kMaxBufferBytes - send_buf.size();
          size_t chunk = std::min(room, len - offset);
          send_buf.insert(send_buf.end(), ptr + offset, ptr + offset + chunk);
          offset += chunk;
        }
        if (auto c = conn.lock()) {
          c->Wake();
        }
      }
      return true;
    }

    void CloseWrite() override {
      {
        std::lock_guard<std::mutex> lk(mu);
        if (send_eof) {
          return;
        }
        send_eof = true;
      }
      if (auto c = conn.lock()) {
        c->Wake();
      }
    }

    void Close() override {
      {
        std::lock_guard<std::mutex> lk(mu);
        if (closed) {
          return;
        }
        reset_requested = true;
        closed = true;
        send_eof = true;
        recv_eof = true;
        cv.notify_all();
      }
      if (auto c = conn.lock()) {
        c->Wake();
      }
    }
  };

  static std::shared_ptr<Connection> Connect(uint16_t port,
                                             const std::shared_ptr<platform::CancelToken>& cancel,
                                             std::string* error) {
    auto fd = platform::DialTcp("127.0.0.1", port, std::chrono::milliseconds(5000), cancel, error);
    if (!fd) {
      return nullptr;
    }
    platform::SetNonBlocking(fd.get(), true);

    int wake[2]{-1, -1};
    if (::pipe(wake) != 0) {
      if (error != nullptr) {
        *error = std::string("pipe: ") + std::strerror(errno);
      }
      return nullptr;
    }
    platform::SetCloexec(wake[0]);
    platform::SetCloexec(wake[1]);
    platform::SetNonBlocking(wake[0], true);
    platform::SetNonBlocking(wake[1], true);

    auto c = std::shared_ptr<Connection>(new Connection(std::move(fd), wake[0], wake[1]));
    if (!c->InitSession(error)) {
      return nullptr;
    }
    c->io_thread_ = std::thread([raw = c.get()]() { raw->RunLoop(); });
    return c;
  }

  ~Connection() {
    Shutdown();
    if (io_thread_.joinable()) {
      io_thread_.join();
    }
    if (session_ != nullptr) {
      nghttp2_session_del(session_);
    }
  }

  bool alive() const {
    return alive_.load(std::memory_order_acquire);
  }

  void Shutdown() {
    stop_.store(true, std::memory_order_release);
    Wake();
  }

  void Wake() {
    char b = 1;
    ssize_t ignored = ::write(wake_w_.get(), &b, 1);
    (void)ignored;
  }

  std::shared_ptr<StreamState> OpenStream(const std::string& authority,
                                          const std::shared_ptr<platform::CancelToken>& cancel,
                                          std::string* error) {
    auto s = std::make_shared<StreamState>();
    s->conn = weak_from_this();
    s->authority = authority;
    {
      std::lock_guard<std::mutex> lk(mu_);
      if (!alive_.load(std::memory_order_acquire)) {
        if (error != nullptr) {
          *error = fatal_error_.empty() ? "HTTP/2 connection closed" : fatal_error_;
        }
        return nullptr;
      }
      pending_opens_.push_back(s);
    }
    Wake();

    platform::CancelToken::Registration reg;
    if (cancel) {
      reg = cancel->OnCancel([s]() {
        std::lock_guard<std::mutex> lk(s->mu);
        s->cv.notify_all();
      });
    }
    std::unique_lock<std::mutex> lk(s->mu);
    s->cv.wait(lk, [&]() {
      return s->headers_received || s->closed || (cancel && cancel->IsCancelled());
    });
    if (cancel && cancel->IsCancelled()) {
      lk.unlock();
      s->Close();
      if (error != nullptr) {
        *error = "cancelled";
      }
      return nullptr;
    }
    if (!s->headers_received) {
      if (error != nullptr) {
        *error = s->error.empty() ? "HTTP/2 stream closed before response headers" : s->error;
      }
      return nullptr;
    }
    return s;
  }

 private:
  Connection(platform::UniqueFd fd, int wake_r, int wake_w)
      : fd_(std::move(fd)), wake_r_(wake_r), wake_w_(wake_w) {}

  bool InitSession(std::string* error) {
    nghttp2_session_callbacks* cbs = nullptr;
    if (nghttp2_session_callbacks_new(&cbs) != 0) {
      if (error != nullptr) {
        *error = "nghttp2_session_callbacks_new failed";
      }
      return false;
    }
    nghttp2_session_callbacks_set_on_header_callback(cbs, &Connection::OnHeader);
    nghttp2_session_callbacks_set_on_data_chunk_recv_callback(cbs, &Connection::OnDataChunkRecv);
    nghttp2_session_callbacks_set_on_frame_recv_callback(cbs, &Connection::OnFrameRecv);
    nghttp2_session_callbacks_set_on_stream_close_callback(cbs, &Connection::OnStreamClose);

    nghttp2_option* opt = nullptr;
    nghttp2_option_new(&opt);
    nghttp2_option_set_no_auto_window_update(opt, 1);

    int rc = nghttp2_session_client_new2(&session_, cbs, this, opt);
    nghttp2_option_del(opt);
    nghttp2_session_callbacks_del(cbs);
    if (rc != 0) {
      if (error != nullptr) {
        *error = std::string("nghttp2_session_client_new2: ") + nghttp2_strerror(rc);
      }
      return false;
    }

    nghttp2_settings_entry iv[] = {
        {NGHTTP2_SETTINGS_ENABLE_PUSH, 0},
        {NGHTTP2_SETTINGS_INITIAL_WINDOW_SIZE, kInitialStreamWindow},
    };
    nghttp2_submit_settings(session_, NGHTTP2_FLAG_NONE, iv, 2);
    nghttp2_session_set_local_window_size(session_, NGHTTP2_FLAG_NONE, 0, kInitialConnWindow);
    return true;
  }

  static ssize_t DataReadCallback(nghttp2_session*, int32_t, uint8_t* buf, size_t length,
                                  uint32_t* data_flags, nghttp2_data_source* source, void*) {
    auto* st = static_cast<StreamState*>(source->ptr);
    std::lock_guard<std::mutex> lk(st->mu);
    if (st->reset_requested) {
      return NGHTTP2_ERR_TEMPORAL_CALLBACK_FAILURE;
    }
    size_t avail = st->send_buf.size();
    if (avail > 0) {
      size_t n = std::min(length, avail);
      for (size_t i = 0; i < n; ++i) {
        buf[i] = static_cast<uint8_t>(st->send_buf.front());
        st->send_buf.pop_front();
      }
      if (st->send_buf.empty() && st->send_eof) {
        *data_flags |= NGHTTP2_DATA_FLAG_EOF;
      }
      st->cv.notify_all();
      return static_cast<ssize_t>(n);
    }
    if (st->send_eof) {
      *data_flags |= NGHTTP2_DATA_FLAG_EOF;
      return 0;
    }
    return NGHTTP2_ERR_DEFERRED;
  }

  static int OnHeader(nghttp2_session*, const nghttp2_frame* frame, const uint8_t* name,
                      size_t namelen, const uint8_t* value, size_t valuelen, uint8_t,
                      void* user_data) {
    if (frame->hd.type != NGHTTP2_HEADERS || frame->headers.cat != NGHTTP2_HCAT_RESPONSE) {
      return 0;
    }
    auto* self = static_cast<Connection*>(user_data);
    auto it = self->streams_.find(frame->hd.stream_id);
    if (it == self->streams_.end()) {
      return 0;
    }
    if (namelen == 7 && std::memcmp(name, ":status", 7) == 0) {
      std::string s(reinterpret_cast<const char*>(value), valuelen);
      std::lock_guard<std::mutex> lk(it->second->mu);
      it->second->status = std::atoi(s.c_str());
    }
    return 0;
  }

  static int OnFrameRecv(nghttp2_session*, const nghttp2_frame* frame, void* user_data) {
    auto* self = static_cast<Connection*>(user_data);
    auto it = self->streams_.find(frame->hd.stream_id);
    if (it == self->streams_.end()) {
      return 0;
    }
    auto& st = it->second;
    if (frame->hd.type == NGHTTP2_HEADERS && frame->headers.cat == NGHTTP2_HCAT_RESPONSE) {
      std::lock_guard<std::mutex> lk(st->mu);
      st->headers_received = true;
      if ((frame->hd.flags & NGHTTP2_FLAG_END_STREAM) != 0) {
        st->recv_eof = true;
      }
      st->cv.notify_all();
    } else if (frame->hd.type == NGHTTP2_DATA && (frame->hd.flags & NGHTTP2_FLAG_END_STREAM) != 0) {
      std::lock_guard<std::mutex> lk(st->mu);
      st->recv_eof = true;
      st->cv.notify_all();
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
    std::lock_guard<std::mutex> lk(st->mu);
    st->recv_buf.insert(st->recv_buf.end(), reinterpret_cast<const char*>(data),
                        reinterpret_cast<const char*>(data) + len);
    st->cv.notify_all();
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
    std::lock_guard<std::mutex> lk(st->mu);
    st->recv_eof = true;
    st->closed = true;
    if (error_code != NGHTTP2_NO_ERROR && st->error.empty()) {
      st->error = "HTTP/2 stream closed with error code " + std::to_string(error_code);
    }
    st->cv.notify_all();
    return 0;
  }

  void ProcessPendingActions() {
    std::vector<std::shared_ptr<StreamState>> opens;
    {
      std::lock_guard<std::mutex> lk(mu_);
      opens.swap(pending_opens_);
    }
    for (auto& st : opens) {
      nghttp2_nv hdrs[] = {
          MakeNv(":method", "CONNECT"),
          MakeNv(":authority", st->authority),
      };
      nghttp2_data_provider prd{};
      prd.source.ptr = st.get();
      prd.read_callback = &Connection::DataReadCallback;
      int32_t sid = nghttp2_submit_request(session_, nullptr, hdrs, 2, &prd, st.get());
      if (sid < 0) {
        std::lock_guard<std::mutex> lk(st->mu);
        st->closed = true;
        st->error = std::string("nghttp2_submit_request: ") + nghttp2_strerror(sid);
        st->cv.notify_all();
      } else {
        st->stream_id = sid;
        streams_[sid] = st;
      }
    }

    for (auto& [sid, st] : streams_) {
      bool resume = false;
      bool reset = false;
      size_t consumed = 0;
      {
        std::lock_guard<std::mutex> lk(st->mu);
        if (st->reset_requested) {
          reset = true;
        } else if (!st->send_buf.empty() || st->send_eof) {
          resume = true;
        }
        consumed = st->consumed_pending;
        st->consumed_pending = 0;
      }
      if (reset) {
        nghttp2_submit_rst_stream(session_, NGHTTP2_FLAG_NONE, sid, NGHTTP2_CANCEL);
      } else {
        if (resume) {
          nghttp2_session_resume_data(session_, sid);
        }
        if (consumed > 0) {
          nghttp2_session_consume(session_, sid, consumed);
        }
      }
    }
  }

  void DrainWakePipe() {
    char buf[64];
    while (::read(wake_r_.get(), buf, sizeof(buf)) > 0) {
    }
  }

  bool FlushOutbound(std::string* err) {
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
        if (err != nullptr) {
          *err = std::string("send: ") + std::strerror(errno);
        }
        return false;
      }
      const uint8_t* data = nullptr;
      ssize_t len = nghttp2_session_mem_send(session_, &data);
      if (len < 0) {
        if (err != nullptr) {
          *err =
              std::string("nghttp2_session_mem_send: ") + nghttp2_strerror(static_cast<int>(len));
        }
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
    std::string fatal;
    while (!stop_.load(std::memory_order_acquire)) {
      ProcessPendingActions();
      if (!FlushOutbound(&fatal)) {
        break;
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
        fatal = std::string("poll: ") + std::strerror(errno);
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
              fatal = std::string("nghttp2_session_mem_recv: ") +
                      nghttp2_strerror(static_cast<int>(consumed));
              ok = false;
              break;
            }
            continue;
          }
          if (n == 0) {
            fatal = "EOF";
            ok = false;
            break;
          }
          if (errno == EINTR) {
            continue;
          }
          if (errno == EAGAIN || errno == EWOULDBLOCK) {
            break;
          }
          fatal = std::string("recv: ") + std::strerror(errno);
          ok = false;
          break;
        }
        if (!ok) {
          break;
        }
      }
    }

    {
      std::lock_guard<std::mutex> lk(mu_);
      alive_.store(false, std::memory_order_release);
      fatal_error_ = fatal.empty() ? "connection closed" : fatal;
      for (auto& st : pending_opens_) {
        std::lock_guard<std::mutex> slk(st->mu);
        st->closed = true;
        st->recv_eof = true;
        st->error = fatal_error_;
        st->cv.notify_all();
      }
      pending_opens_.clear();
    }
    for (auto& [_, st] : streams_) {
      std::lock_guard<std::mutex> slk(st->mu);
      st->closed = true;
      st->recv_eof = true;
      if (st->error.empty()) {
        st->error = fatal_error_;
      }
      st->cv.notify_all();
    }
    streams_.clear();
    fd_.Reset();
  }

  platform::UniqueFd fd_;
  platform::UniqueFd wake_r_;
  platform::UniqueFd wake_w_;
  nghttp2_session* session_ = nullptr;
  std::atomic<bool> alive_{true};
  std::atomic<bool> stop_{false};
  std::mutex mu_;
  std::string fatal_error_;
  std::vector<std::shared_ptr<StreamState>> pending_opens_;
  std::unordered_map<int32_t, std::shared_ptr<StreamState>> streams_;
  std::string out_buf_;
  size_t out_offset_ = 0;
  std::thread io_thread_;
};

H2ConnectPool::H2ConnectPool(uint16_t port) : port_(port) {}

H2ConnectPool::~H2ConnectPool() {
  CloseAll();
}

std::shared_ptr<H2ConnectStream> H2ConnectPool::OpenConnect(
    const std::string& authority, const std::shared_ptr<platform::CancelToken>& cancel,
    std::string* error) {
  for (int attempt = 0; attempt < 2; ++attempt) {
    std::shared_ptr<Connection> conn;
    {
      std::lock_guard<std::mutex> lk(mutex_);
      if (active_ && active_->alive()) {
        conn = active_;
      }
    }
    bool reused = (conn != nullptr);
    if (!conn) {
      conn = Connection::Connect(port_, cancel, error);
      if (!conn) {
        return nullptr;
      }
      std::lock_guard<std::mutex> lk(mutex_);
      active_ = conn;
    }
    std::string stream_err;
    auto stream = conn->OpenStream(authority, cancel, &stream_err);
    if (stream != nullptr) {
      return stream;
    }
    if (!reused || (cancel && cancel->IsCancelled())) {
      if (error != nullptr) {
        *error = stream_err;
      }
      return nullptr;
    }
    // Cached connection died while idle; drop it and dial once more.
    std::lock_guard<std::mutex> lk(mutex_);
    if (active_ == conn) {
      active_.reset();
    }
  }
  return nullptr;
}

void H2ConnectPool::CloseAll() {
  std::shared_ptr<Connection> conn;
  {
    std::lock_guard<std::mutex> lk(mutex_);
    conn = std::move(active_);
  }
  if (conn) {
    conn->Shutdown();
  }
}

}  // namespace rose::http
