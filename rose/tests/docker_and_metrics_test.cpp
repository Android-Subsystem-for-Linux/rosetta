#include <gtest/gtest.h>
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Warray-bounds"
#include <httplib.h>
#pragma GCC diagnostic pop
#include <nghttp2/nghttp2.h>
#include <poll.h>
#include <sys/socket.h>
#include <unistd.h>

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstring>
#include <mutex>
#include <sstream>
#include <string>
#include <thread>
#include <vector>

#include "http/h2_client.hpp"
#include "platform/cancel.hpp"
#include "platform/fd.hpp"
#include "platform/net.hpp"
#include "runsc/cmd_metric_server.hpp"

namespace rose {
namespace {

nghttp2_nv MakeNv(std::string_view name, std::string_view val) {
  return {
      const_cast<uint8_t*>(reinterpret_cast<const uint8_t*>(name.data())),
      const_cast<uint8_t*>(reinterpret_cast<const uint8_t*>(val.data())),
      name.size(),
      val.size(),
      NGHTTP2_NV_FLAG_NONE,
  };
}

// Minimal h2c CONNECT echo server that verifies request half-close semantics:
// waits for request END_STREAM, then replies with "echo:" + accumulated request + END_STREAM.
class TestH2ConnectServer {
 public:
  TestH2ConnectServer() {
    std::string err;
    listen_fd_ = platform::ListenTcp("127.0.0.1", 0, &port_, nullptr, &err);
    EXPECT_TRUE(listen_fd_.valid()) << err;
    cancel_ = platform::CancelToken::Create();
    thread_ = std::thread([this]() { ServeOne(); });
  }

  ~TestH2ConnectServer() {
    cancel_->Cancel();
    listen_fd_.Reset();
    if (thread_.joinable()) {
      thread_.join();
    }
  }

  uint16_t port() const {
    return port_;
  }
  std::string last_authority() const {
    return authority_;
  }

 private:
  struct StreamData {
    std::string body;
    std::string reply;
    size_t sent = 0;
    bool ready = false;
  };

  static int OnHeader(nghttp2_session*, const nghttp2_frame* frame, const uint8_t* name,
                      size_t nlen, const uint8_t* val, size_t vlen, uint8_t, void* ud) {
    auto* self = static_cast<TestH2ConnectServer*>(ud);
    if (frame->hd.type == NGHTTP2_HEADERS && nlen == 10 &&
        std::memcmp(name, ":authority", 10) == 0) {
      self->authority_.assign(reinterpret_cast<const char*>(val), vlen);
    }
    return 0;
  }

  static int OnFrameRecv(nghttp2_session* session, const nghttp2_frame* frame, void* ud) {
    auto* self = static_cast<TestH2ConnectServer*>(ud);
    if (frame->hd.type == NGHTTP2_HEADERS && frame->headers.cat == NGHTTP2_HCAT_REQUEST) {
      auto& st = self->streams_[frame->hd.stream_id];
      nghttp2_nv hdrs[] = {MakeNv(":status", "200")};
      nghttp2_data_provider prd{};
      prd.source.ptr = &st;
      prd.read_callback = [](nghttp2_session*, int32_t, uint8_t* buf, size_t len, uint32_t* flags,
                             nghttp2_data_source* src, void*) -> ssize_t {
        auto* s = static_cast<StreamData*>(src->ptr);
        if (!s->ready)
          return NGHTTP2_ERR_DEFERRED;
        size_t rem = s->reply.size() - s->sent;
        size_t n = std::min(len, rem);
        if (n > 0) {
          std::memcpy(buf, s->reply.data() + s->sent, n);
          s->sent += n;
        }
        if (s->sent == s->reply.size()) {
          *flags |= NGHTTP2_DATA_FLAG_EOF;
        }
        return static_cast<ssize_t>(n);
      };
      nghttp2_submit_response(session, frame->hd.stream_id, hdrs, 1, &prd);
    }
    if ((frame->hd.type == NGHTTP2_HEADERS || frame->hd.type == NGHTTP2_DATA) &&
        (frame->hd.flags & NGHTTP2_FLAG_END_STREAM) != 0) {
      auto it = self->streams_.find(frame->hd.stream_id);
      if (it != self->streams_.end()) {
        it->second.reply = "echo:" + it->second.body;
        it->second.ready = true;
        nghttp2_session_resume_data(session, frame->hd.stream_id);
      }
    }
    return 0;
  }

  static int OnDataChunk(nghttp2_session*, uint8_t, int32_t sid, const uint8_t* data, size_t len,
                         void* ud) {
    auto* self = static_cast<TestH2ConnectServer*>(ud);
    self->streams_[sid].body.append(reinterpret_cast<const char*>(data), len);
    return 0;
  }

  void ServeOne() {
    bool cancelled = false;
    std::string err;
    auto client = platform::AcceptSocket(listen_fd_.get(), cancel_, &cancelled, &err);
    if (!client)
      return;
    platform::SetNonBlocking(client.get(), true);

    nghttp2_session_callbacks* cbs = nullptr;
    nghttp2_session_callbacks_new(&cbs);
    nghttp2_session_callbacks_set_on_header_callback(cbs, &TestH2ConnectServer::OnHeader);
    nghttp2_session_callbacks_set_on_frame_recv_callback(cbs, &TestH2ConnectServer::OnFrameRecv);
    nghttp2_session_callbacks_set_on_data_chunk_recv_callback(cbs,
                                                              &TestH2ConnectServer::OnDataChunk);
    nghttp2_session* session = nullptr;
    nghttp2_session_server_new(&session, cbs, this);
    nghttp2_session_callbacks_del(cbs);
    nghttp2_submit_settings(session, NGHTTP2_FLAG_NONE, nullptr, 0);

    std::string out_buf;
    size_t out_off = 0;
    while (!cancel_->IsCancelled()) {
      while (true) {
        if (out_off < out_buf.size()) {
          ssize_t n = ::send(client.get(), out_buf.data() + out_off, out_buf.size() - out_off,
                             MSG_NOSIGNAL);
          if (n > 0) {
            out_off += static_cast<size_t>(n);
            if (out_off == out_buf.size()) {
              out_buf.clear();
              out_off = 0;
            }
            continue;
          }
          if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK))
            break;
          goto finish;
        }
        const uint8_t* ptr = nullptr;
        ssize_t n = nghttp2_session_mem_send(session, &ptr);
        if (n <= 0)
          break;
        out_buf.assign(reinterpret_cast<const char*>(ptr), static_cast<size_t>(n));
        out_off = 0;
      }

      struct pollfd pfds[2]{};
      pfds[0] = {
          client.get(),
          static_cast<short>(
              POLLIN |
              ((out_off < out_buf.size() || nghttp2_session_want_write(session)) ? POLLOUT : 0)),
          0};
      pfds[1] = {cancel_->wait_fd(), POLLIN, 0};
      if (::poll(pfds, 2, -1) <= 0)
        break;
      if ((pfds[1].revents & (POLLIN | POLLHUP)) != 0)
        break;
      if ((pfds[0].revents & (POLLIN | POLLHUP | POLLERR)) != 0) {
        uint8_t buf[8192];
        while (true) {
          ssize_t n = ::recv(client.get(), buf, sizeof(buf), 0);
          if (n > 0) {
            if (nghttp2_session_mem_recv(session, buf, static_cast<size_t>(n)) < 0)
              goto finish;
            continue;
          }
          if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK))
            break;
          goto finish;
        }
      }
    }
  finish:
    nghttp2_session_del(session);
  }

  platform::UniqueFd listen_fd_;
  uint16_t port_ = 0;
  std::shared_ptr<platform::CancelToken> cancel_;
  std::unordered_map<int32_t, StreamData> streams_;
  std::string authority_;
  std::thread thread_;
};

TEST(DockerH2ClientTest, MultiplexesConnectStreamsWithHalfClose) {
  TestH2ConnectServer server;
  http::H2ConnectPool pool(server.port());
  auto cancel = platform::CancelToken::Create();
  std::string err;

  auto s1 = pool.OpenConnect("docker:80", cancel, &err);
  ASSERT_NE(s1, nullptr) << err;
  EXPECT_EQ(s1->status_code(), 200);

  auto s2 = pool.OpenConnect("docker:80", cancel, &err);
  ASSERT_NE(s2, nullptr) << err;
  EXPECT_EQ(s2->status_code(), 200);

  const std::string p1 = "stream-one-payload";
  const std::string p2 = "stream-two-payload";
  ASSERT_TRUE(s1->WriteAll(p1.data(), p1.size(), cancel, &err)) << err;
  ASSERT_TRUE(s2->WriteAll(p2.data(), p2.size(), cancel, &err)) << err;
  s1->CloseWrite();
  s2->CloseWrite();

  auto read_all = [&](const std::shared_ptr<http::H2ConnectStream>& s) {
    std::string out;
    char buf[128];
    while (true) {
      ssize_t n = s->Read(buf, sizeof(buf), cancel, &err);
      if (n <= 0)
        break;
      out.append(buf, static_cast<size_t>(n));
    }
    return out;
  };
  EXPECT_EQ(read_all(s1), "echo:" + p1);
  EXPECT_EQ(read_all(s2), "echo:" + p2);
  EXPECT_EQ(server.last_authority(), "docker:80");
  pool.CloseAll();
}

TEST(MetricServerTest, ServesMergedMetricsValidatesFilterAndRejectsConcurrentScrapes) {
  std::atomic<bool> block_scrape{false};
  std::mutex block_mu;
  std::condition_variable block_cv;
  std::atomic<bool> entered_scrape{false};

  auto query_fn = [&](const std::shared_ptr<platform::CancelToken>&,
                      const rosetta::runsc::Start& start, std::string* out, std::string*) -> bool {
    if (start.has_list_containers()) {
      if (block_scrape.load()) {
        entered_scrape.store(true);
        block_cv.notify_all();
        std::unique_lock<std::mutex> lk(block_mu);
        block_cv.wait_for(lk, std::chrono::seconds(5), [&]() { return !block_scrape.load(); });
      }
      *out = R"([
        {"id":"c1","status":"running"},
        {"id":"c2","status":"paused"},
        {"id":"c3","status":"stopped"}
      ])";
      return true;
    }
    if (start.has_export_metrics()) {
      const auto& cid = start.export_metrics().container_id();
      if (cid == "c1") {
        *out = "# HELP runsc_cpu CPU ticks\n# TYPE runsc_cpu counter\nrunsc_cpu{id=\"c1\"} 10\n";
        return true;
      }
      if (cid == "c2") {
        *out = "# HELP runsc_cpu CPU ticks\n# TYPE runsc_cpu counter\nrunsc_cpu{id=\"c2\"} 25\n";
        return true;
      }
    }
    return false;
  };

  runsc::MetricServerConfig cfg{"127.0.0.1:0", "runsc_"};
  runsc::MetricServer server(cfg, "dev-1", query_fn);
  auto cancel = platform::CancelToken::Create();

  std::mutex out_mu;
  std::condition_variable out_cv;
  std::string bound_url;
  class NotifyStreamBuf : public std::stringbuf {
   public:
    NotifyStreamBuf(std::mutex* m, std::condition_variable* cv, std::string* url)
        : mu_(m), cv_(cv), url_(url) {}
    int sync() override {
      std::lock_guard<std::mutex> lk(*mu_);
      *url_ = str();
      cv_->notify_all();
      return 0;
    }

   private:
    std::mutex* mu_;
    std::condition_variable* cv_;
    std::string* url_;
  } buf(&out_mu, &out_cv, &bound_url);
  std::ostream url_out(&buf);

  std::string run_err;
  std::thread srv_thread([&]() { server.Run(cancel, &url_out, &run_err); });

  {
    std::unique_lock<std::mutex> lk(out_mu);
    ASSERT_TRUE(out_cv.wait_for(lk, std::chrono::seconds(5), [&]() {
      return bound_url.find("/metrics\n") != std::string::npos;
    }));
  }
  // Extract port from "http://127.0.0.1:<port>/metrics\n".
  size_t colon = bound_url.rfind(':');
  size_t slash = bound_url.find("/metrics");
  int port = std::atoi(bound_url.substr(colon + 1, slash - colon - 1).c_str());
  ASSERT_GT(port, 0);

  httplib::Client client("127.0.0.1", port);
  auto ok_res = client.Get("/metrics");
  ASSERT_TRUE(ok_res);
  EXPECT_EQ(ok_res->status, 200);
  EXPECT_NE(ok_res->get_header_value("Content-Type").find("text/plain"), std::string::npos);
  EXPECT_NE(ok_res->body.find("runsc_cpu{id=\"c1\"} 10"), std::string::npos);
  EXPECT_NE(ok_res->body.find("runsc_cpu{id=\"c2\"} 25"), std::string::npos);

  // Invalid RE2 filter returns HTTP 400.
  auto bad_res = client.Get("/metrics?runsc-sandbox-metrics-filter=%5Bunclosed");
  ASSERT_TRUE(bad_res);
  EXPECT_EQ(bad_res->status, 400);

  // Concurrent scrape returns HTTP 503.
  block_scrape.store(true);
  std::thread slow_req([&]() {
    httplib::Client c1("127.0.0.1", port);
    auto r = c1.Get("/metrics");
    EXPECT_TRUE(r && r->status == 200);
  });
  {
    std::unique_lock<std::mutex> lk(block_mu);
    ASSERT_TRUE(
        block_cv.wait_for(lk, std::chrono::seconds(5), [&]() { return entered_scrape.load(); }));
  }
  auto busy_res = client.Get("/metrics");
  ASSERT_TRUE(busy_res);
  EXPECT_EQ(busy_res->status, 503);

  {
    std::lock_guard<std::mutex> lk(block_mu);
    block_scrape.store(false);
  }
  block_cv.notify_all();
  slow_req.join();

  cancel->Cancel();
  srv_thread.join();
}

}  // namespace
}  // namespace rose
