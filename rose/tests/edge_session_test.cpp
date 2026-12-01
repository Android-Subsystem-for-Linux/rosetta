#include "runsc/edge_session.hpp"

#include <gtest/gtest.h>
#include <nghttp2/nghttp2.h>
#include <poll.h>
#include <sys/socket.h>
#include <unistd.h>

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstring>
#include <deque>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "grpc/h2_server.hpp"
#include "platform/cancel.hpp"
#include "platform/fd.hpp"
#include "platform/net.hpp"
#include "rosetta/runsc/runsc.pb.h"
#include "runsc/cmd_line.hpp"

namespace rose::runsc {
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

// Real HTTP/2 gRPC client over loopback TCP used to drive EdgeSession end-to-end.
class TestGrpcAttachClient {
 public:
  TestGrpcAttachClient(uint16_t port, const std::vector<std::string>& tokens) : tokens_(tokens) {
    std::string err;
    fd_ = platform::DialTcp("127.0.0.1", port, std::chrono::milliseconds(5000), nullptr, &err);
    EXPECT_TRUE(fd_.valid()) << err;
    platform::SetNonBlocking(fd_.get(), true);
    int w[2]{-1, -1};
    EXPECT_EQ(::pipe(w), 0);
    wake_r_.Reset(w[0]);
    wake_w_.Reset(w[1]);
    platform::SetNonBlocking(wake_r_.get(), true);
    platform::SetNonBlocking(wake_w_.get(), true);

    nghttp2_session_callbacks* cbs = nullptr;
    nghttp2_session_callbacks_new(&cbs);
    nghttp2_session_callbacks_set_on_header_callback(cbs, &TestGrpcAttachClient::OnHeader);
    nghttp2_session_callbacks_set_on_frame_recv_callback(cbs, &TestGrpcAttachClient::OnFrameRecv);
    nghttp2_session_callbacks_set_on_data_chunk_recv_callback(cbs,
                                                              &TestGrpcAttachClient::OnDataChunk);
    nghttp2_session_callbacks_set_on_stream_close_callback(cbs,
                                                           &TestGrpcAttachClient::OnStreamClose);
    nghttp2_session_client_new(&session_, cbs, this);
    nghttp2_session_callbacks_del(cbs);

    nghttp2_settings_entry iv[] = {
        {NGHTTP2_SETTINGS_ENABLE_PUSH, 0},
        {NGHTTP2_SETTINGS_INITIAL_WINDOW_SIZE, 1024 * 1024},
    };
    nghttp2_submit_settings(session_, NGHTTP2_FLAG_NONE, iv, 2);

    std::vector<nghttp2_nv> hdrs;
    hdrs.push_back(MakeNv(":method", "POST"));
    hdrs.push_back(MakeNv(":scheme", "http"));
    hdrs.push_back(MakeNv(":authority", "127.0.0.1"));
    hdrs.push_back(MakeNv(":path", "/rosetta.runsc.RunscEdge/Attach"));
    hdrs.push_back(MakeNv("content-type", "application/grpc"));
    for (const auto& t : tokens_) {
      hdrs.push_back(MakeNv("x-rosetta-token", t));
    }
    nghttp2_data_provider prd{};
    prd.source.ptr = this;
    prd.read_callback = &TestGrpcAttachClient::DataRead;
    stream_id_ = nghttp2_submit_request(session_, nullptr, hdrs.data(), hdrs.size(), &prd, this);
    EXPECT_GT(stream_id_, 0);

    io_thread_ = std::thread([this]() { RunLoop(); });
  }

  ~TestGrpcAttachClient() {
    Abort();
    if (io_thread_.joinable()) {
      io_thread_.join();
    }
    if (session_ != nullptr) {
      nghttp2_session_del(session_);
    }
  }

  bool Send(const rosetta::runsc::UpFrame& frame) {
    std::string payload;
    if (!frame.SerializeToString(&payload)) {
      return false;
    }
    uint32_t len = static_cast<uint32_t>(payload.size());
    uint8_t hdr[5]{0, static_cast<uint8_t>((len >> 24) & 0xFF),
                   static_cast<uint8_t>((len >> 16) & 0xFF),
                   static_cast<uint8_t>((len >> 8) & 0xFF), static_cast<uint8_t>(len & 0xFF)};
    {
      std::lock_guard<std::mutex> lk(mu_);
      if (closed_) {
        return false;
      }
      send_buf_.insert(send_buf_.end(), reinterpret_cast<const char*>(hdr),
                       reinterpret_cast<const char*>(hdr) + 5);
      send_buf_.insert(send_buf_.end(), payload.begin(), payload.end());
    }
    Wake();
    return true;
  }

  void CloseSend() {
    {
      std::lock_guard<std::mutex> lk(mu_);
      send_eof_ = true;
    }
    Wake();
  }

  void Abort() {
    stop_.store(true, std::memory_order_release);
    Wake();
  }

  bool Recv(rosetta::runsc::DownFrame* out, int* grpc_status = nullptr) {
    std::vector<uint8_t> hdr(5);
    if (!ReadExact(hdr.data(), 5)) {
      if (grpc_status != nullptr) {
        std::lock_guard<std::mutex> lk(mu_);
        *grpc_status = grpc_status_;
      }
      return false;
    }
    uint32_t len = (static_cast<uint32_t>(hdr[1]) << 24) | (static_cast<uint32_t>(hdr[2]) << 16) |
                   (static_cast<uint32_t>(hdr[3]) << 8) | static_cast<uint32_t>(hdr[4]);
    std::string payload(len, '\0');
    if (len > 0 && !ReadExact(reinterpret_cast<uint8_t*>(payload.data()), len)) {
      if (grpc_status != nullptr) {
        std::lock_guard<std::mutex> lk(mu_);
        *grpc_status = grpc_status_;
      }
      return false;
    }
    return out->ParseFromArray(payload.data(), static_cast<int>(payload.size()));
  }

 private:
  void Wake() {
    char b = 1;
    ssize_t ignored = ::write(wake_w_.get(), &b, 1);
    (void)ignored;
  }

  bool ReadExact(uint8_t* dst, size_t n) {
    size_t got = 0;
    while (got < n) {
      std::unique_lock<std::mutex> lk(mu_);
      bool ok = cv_.wait_for(lk, std::chrono::seconds(5),
                             [&]() { return !recv_buf_.empty() || closed_; });
      if (!ok || recv_buf_.empty()) {
        return false;
      }
      size_t take = std::min(n - got, recv_buf_.size());
      for (size_t i = 0; i < take; ++i) {
        dst[got + i] = static_cast<uint8_t>(recv_buf_.front());
        recv_buf_.pop_front();
      }
      got += take;
    }
    return true;
  }

  static ssize_t DataRead(nghttp2_session*, int32_t, uint8_t* buf, size_t len, uint32_t* flags,
                          nghttp2_data_source* src, void*) {
    auto* self = static_cast<TestGrpcAttachClient*>(src->ptr);
    std::lock_guard<std::mutex> lk(self->mu_);
    if (!self->send_buf_.empty()) {
      size_t n = std::min(len, self->send_buf_.size());
      for (size_t i = 0; i < n; ++i) {
        buf[i] = static_cast<uint8_t>(self->send_buf_.front());
        self->send_buf_.pop_front();
      }
      if (self->send_buf_.empty() && self->send_eof_) {
        *flags |= NGHTTP2_DATA_FLAG_EOF;
      }
      return static_cast<ssize_t>(n);
    }
    if (self->send_eof_) {
      *flags |= NGHTTP2_DATA_FLAG_EOF;
      return 0;
    }
    return NGHTTP2_ERR_DEFERRED;
  }

  static int OnHeader(nghttp2_session*, const nghttp2_frame*, const uint8_t* name, size_t nlen,
                      const uint8_t* val, size_t vlen, uint8_t, void* ud) {
    auto* self = static_cast<TestGrpcAttachClient*>(ud);
    if (nlen == 11 && std::memcmp(name, "grpc-status", 11) == 0) {
      std::string s(reinterpret_cast<const char*>(val), vlen);
      std::lock_guard<std::mutex> lk(self->mu_);
      self->grpc_status_ = std::atoi(s.c_str());
    }
    return 0;
  }

  static int OnFrameRecv(nghttp2_session*, const nghttp2_frame* frame, void* ud) {
    if ((frame->hd.type == NGHTTP2_HEADERS || frame->hd.type == NGHTTP2_DATA) &&
        (frame->hd.flags & NGHTTP2_FLAG_END_STREAM) != 0) {
      auto* self = static_cast<TestGrpcAttachClient*>(ud);
      std::lock_guard<std::mutex> lk(self->mu_);
      self->closed_ = true;
      self->cv_.notify_all();
    }
    return 0;
  }

  static int OnDataChunk(nghttp2_session*, uint8_t, int32_t, const uint8_t* data, size_t len,
                         void* ud) {
    auto* self = static_cast<TestGrpcAttachClient*>(ud);
    std::lock_guard<std::mutex> lk(self->mu_);
    self->recv_buf_.insert(self->recv_buf_.end(), reinterpret_cast<const char*>(data),
                           reinterpret_cast<const char*>(data) + len);
    self->cv_.notify_all();
    return 0;
  }

  static int OnStreamClose(nghttp2_session*, int32_t, uint32_t, void* ud) {
    auto* self = static_cast<TestGrpcAttachClient*>(ud);
    std::lock_guard<std::mutex> lk(self->mu_);
    self->closed_ = true;
    self->cv_.notify_all();
    return 0;
  }

  void RunLoop() {
    std::string out_buf;
    size_t out_off = 0;
    while (!stop_.load(std::memory_order_acquire)) {
      {
        std::lock_guard<std::mutex> lk(mu_);
        if (!send_buf_.empty() || send_eof_) {
          nghttp2_session_resume_data(session_, stream_id_);
        }
      }
      while (true) {
        if (out_off < out_buf.size()) {
          ssize_t n =
              ::send(fd_.get(), out_buf.data() + out_off, out_buf.size() - out_off, MSG_NOSIGNAL);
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
          if (n < 0 && errno == EINTR)
            continue;
          goto done;
        }
        const uint8_t* ptr = nullptr;
        ssize_t n = nghttp2_session_mem_send(session_, &ptr);
        if (n <= 0)
          break;
        out_buf.assign(reinterpret_cast<const char*>(ptr), static_cast<size_t>(n));
        out_off = 0;
      }

      struct pollfd pfds[2]{};
      pfds[0] = {
          fd_.get(),
          static_cast<short>(
              POLLIN |
              ((out_off < out_buf.size() || nghttp2_session_want_write(session_)) ? POLLOUT : 0)),
          0};
      pfds[1] = {wake_r_.get(), POLLIN, 0};
      if (::poll(pfds, 2, -1) < 0) {
        if (errno == EINTR)
          continue;
        break;
      }
      if ((pfds[1].revents & POLLIN) != 0) {
        char b[32];
        while (::read(wake_r_.get(), b, sizeof(b)) > 0) {
        }
      }
      if ((pfds[0].revents & (POLLIN | POLLHUP | POLLERR)) != 0) {
        uint8_t buf[16384];
        while (true) {
          ssize_t n = ::recv(fd_.get(), buf, sizeof(buf), 0);
          if (n > 0) {
            if (nghttp2_session_mem_recv(session_, buf, static_cast<size_t>(n)) < 0)
              goto done;
            continue;
          }
          if (n < 0 && errno == EINTR)
            continue;
          if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK))
            break;
          goto done;
        }
      }
    }
  done:
    std::lock_guard<std::mutex> lk(mu_);
    closed_ = true;
    cv_.notify_all();
    fd_.Reset();
  }

  std::vector<std::string> tokens_;
  platform::UniqueFd fd_;
  platform::UniqueFd wake_r_;
  platform::UniqueFd wake_w_;
  nghttp2_session* session_ = nullptr;
  int32_t stream_id_ = -1;
  std::atomic<bool> stop_{false};
  std::mutex mu_;
  std::condition_variable cv_;
  std::deque<char> send_buf_;
  std::deque<char> recv_buf_;
  bool send_eof_ = false;
  bool closed_ = false;
  int grpc_status_ = -1;
  std::thread io_thread_;
};

struct EdgeHarness {
  EdgeSession session;
  grpc::Server server;
  std::string stdout_data;
  std::string stderr_data;
  std::mutex io_mu;
  std::string input_data;
  size_t input_pos = 0;

  void Start(const std::vector<std::string>& args, std::string input = "", bool accepted = true) {
    input_data = std::move(input);
    std::ostringstream null_out;
    CommandLine cmd(&null_out);
    rosetta::runsc::Start start;
    std::string err;
    ASSERT_EQ(cmd.Parse(args, &start, &err), cli::ParseStatus::kOk) << err;
    session.set_start(std::move(start));
    session.set_token("session-token");
    session.set_stdin_reader([this](void* buf, size_t cap, std::string*) -> ssize_t {
      if (input_pos >= input_data.size())
        return 0;
      size_t n = std::min(cap, input_data.size() - input_pos);
      std::memcpy(buf, input_data.data() + input_pos, n);
      input_pos += n;
      return static_cast<ssize_t>(n);
    });
    session.set_stdout_writer([this](const void* buf, size_t len, std::string*) {
      std::lock_guard<std::mutex> lk(io_mu);
      stdout_data.append(static_cast<const char*>(buf), len);
      return true;
    });
    session.set_stderr_writer([this](const void* buf, size_t len, std::string*) {
      std::lock_guard<std::mutex> lk(io_mu);
      stderr_data.append(static_cast<const char*>(buf), len);
      return true;
    });
    session.set_start_supervisor(
        [](const std::shared_ptr<platform::CancelToken>&, std::string*) { return true; });
    if (accepted) {
      session.MarkAccepted();
    }
    ASSERT_TRUE(server.Start(
        0, [this](grpc::AttachStream& s) { return session.HandleAttach(s); }, &err))
        << err;
  }

  ~EdgeHarness() {
    server.Stop();
  }
};

void SendConnected(TestGrpcAttachClient& c) {
  rosetta::runsc::UpFrame f;
  f.mutable_supervisor_connected();
  ASSERT_TRUE(c.Send(f));
}

void SendExit(TestGrpcAttachClient& c, int32_t code) {
  rosetta::runsc::UpFrame f;
  f.mutable_exit()->set_code(code);
  ASSERT_TRUE(c.Send(f));
}

TEST(EdgeSessionTest, AuthenticatesBeforeClaimAndRejectsDuplicate) {
  EdgeHarness h;
  h.Start({"state", "container"});

  for (const auto& tokens :
       std::vector<std::vector<std::string>>{{}, {"wrong"}, {"session-token", "session-token"}}) {
    TestGrpcAttachClient bad(h.server.bound_port(), tokens);
    rosetta::runsc::DownFrame down;
    int status = -1;
    EXPECT_FALSE(bad.Recv(&down, &status));
    EXPECT_EQ(status, static_cast<int>(grpc::StatusCode::kUnauthenticated));
    EXPECT_FALSE(h.session.IsReady());
  }

  TestGrpcAttachClient good(h.server.bound_port(), {"session-token"});
  SendConnected(good);
  rosetta::runsc::DownFrame first;
  ASSERT_TRUE(good.Recv(&first));
  EXPECT_TRUE(first.has_start());

  TestGrpcAttachClient dup(h.server.bound_port(), {"session-token"});
  rosetta::runsc::DownFrame dup_down;
  int dup_status = -1;
  EXPECT_FALSE(dup.Recv(&dup_down, &dup_status));
  EXPECT_EQ(dup_status, static_cast<int>(grpc::StatusCode::kAlreadyExists));

  SendExit(good, 0);
  int code = -1;
  ASSERT_TRUE(h.session.WaitFinished(&code, std::chrono::seconds(5)));
  EXPECT_EQ(code, 0);
}

TEST(EdgeSessionTest, PreservesArgvAndBinaryStdio) {
  std::string input;
  for (size_t i = 0; i < kEdgeIoBufferBytes; ++i) {
    input.push_back('\0');
    input.push_back('\xff');
    input.push_back('\n');
    input.push_back('x');
  }

  EdgeHarness h;
  h.Start({"exec", "container", "", "two words", "last"}, input);

  TestGrpcAttachClient client(h.server.bound_port(), {"session-token"});
  SendConnected(client);

  rosetta::runsc::DownFrame start_frame;
  ASSERT_TRUE(client.Recv(&start_frame));
  ASSERT_TRUE(start_frame.has_start());
  const auto& argv = start_frame.start().exec().request().overrides().argv();
  ASSERT_EQ(argv.size(), 3);
  EXPECT_EQ(argv.Get(0), "");
  EXPECT_EQ(argv.Get(1), "two words");
  EXPECT_EQ(argv.Get(2), "last");

  std::string received_in;
  while (true) {
    rosetta::runsc::DownFrame chunk;
    ASSERT_TRUE(client.Recv(&chunk));
    if (chunk.kind_case() == rosetta::runsc::DownFrame::kStdinEof) {
      EXPECT_TRUE(chunk.stdin_eof());
      break;
    }
    ASSERT_EQ(chunk.kind_case(), rosetta::runsc::DownFrame::kStdin);
    EXPECT_LE(chunk.stdin().size(), kEdgeIoBufferBytes);
    received_in.append(chunk.stdin());
  }
  EXPECT_EQ(received_in, input);

  std::string block;
  for (size_t i = 0; i < kEdgeIoBufferBytes; ++i) {
    block.push_back('\xff');
    block.push_back('\0');
    block.push_back('\n');
  }
  std::string expected_out;
  for (int i = 0; i < 70; ++i) {
    rosetta::runsc::UpFrame out_frame;
    out_frame.set_stdout(block);
    ASSERT_TRUE(client.Send(out_frame));
    expected_out.append(block);
  }
  {
    rosetta::runsc::UpFrame err_frame;
    err_frame.set_stderr("diagnostic\n");
    ASSERT_TRUE(client.Send(err_frame));
  }
  SendExit(client, 23);

  int code = -1;
  ASSERT_TRUE(h.session.WaitFinished(&code, std::chrono::seconds(5)));
  EXPECT_EQ(code, 23);
  EXPECT_EQ(h.stdout_data, expected_out);
  EXPECT_EQ(h.stderr_data, "diagnostic\n");
}

TEST(EdgeSessionTest, EmptyInputErrorExitAndDisconnectWithoutExit) {
  {
    EdgeHarness h;
    h.Start({"list"});
    TestGrpcAttachClient c(h.server.bound_port(), {"session-token"});
    SendConnected(c);
    rosetta::runsc::DownFrame f;
    ASSERT_TRUE(c.Recv(&f));
    ASSERT_TRUE(c.Recv(&f));
    EXPECT_TRUE(f.stdin_eof());

    rosetta::runsc::UpFrame err_f;
    err_f.mutable_error()->set_message("command failed");
    ASSERT_TRUE(c.Send(err_f));
    SendExit(c, 7);

    int code = -1;
    ASSERT_TRUE(h.session.WaitFinished(&code, std::chrono::seconds(5)));
    EXPECT_EQ(code, 7);
    EXPECT_EQ(h.stderr_data, "command failed\n");
  }
  {
    EdgeHarness h;
    h.Start({"state", "container"});
    TestGrpcAttachClient c(h.server.bound_port(), {"session-token"});
    SendConnected(c);
    rosetta::runsc::DownFrame f;
    ASSERT_TRUE(c.Recv(&f));
    c.CloseSend();

    int code = -1;
    ASSERT_TRUE(h.session.WaitFinished(&code, std::chrono::seconds(5)));
    EXPECT_EQ(code, 1);
    EXPECT_NE(h.stderr_data.find("EOF"), std::string::npos);
  }
}

TEST(EdgeSessionTest, RelaysSocketHalfClose) {
  uint16_t port = 0;
  std::string err;
  auto listener = platform::ListenTcp("127.0.0.1", 0, &port, nullptr, &err);
  ASSERT_TRUE(listener.valid()) << err;
  auto peer = platform::DialTcp("127.0.0.1", port, std::chrono::seconds(5), nullptr, &err);
  ASSERT_TRUE(peer.valid()) << err;
  auto sock = platform::AcceptSocket(listener.get(), nullptr, nullptr, &err);
  ASSERT_TRUE(sock.valid()) << err;

  EdgeHarness h;
  h.Start({"port-forward", "container", "8080"});
  int sock_fd = sock.get();
  h.session.set_stdin_reader([sock_fd](void* buf, size_t cap, std::string* e) -> ssize_t {
    return platform::ReadCancelable(sock_fd, buf, cap, nullptr, nullptr, e);
  });
  h.session.set_stdout_writer([sock_fd](const void* buf, size_t len, std::string* e) {
    return platform::WriteAllCancelable(sock_fd, buf, len, nullptr, e);
  });
  h.session.set_close_output(
      [sock_fd](std::string* e) { return platform::ShutdownWrite(sock_fd, e); });

  TestGrpcAttachClient client(h.server.bound_port(), {"session-token"});
  SendConnected(client);
  {
    rosetta::runsc::UpFrame f;
    f.set_stdout("response");
    ASSERT_TRUE(client.Send(f));
  }
  {
    rosetta::runsc::UpFrame f;
    f.set_stdout_eof(true);
    ASSERT_TRUE(client.Send(f));
  }

  rosetta::runsc::DownFrame start_f;
  ASSERT_TRUE(client.Recv(&start_f));
  EXPECT_EQ(start_f.start().port_forward().port(), 8080u);

  std::string peer_got;
  char buf[64];
  while (true) {
    ssize_t n = ::read(peer.get(), buf, sizeof(buf));
    if (n <= 0)
      break;
    peer_got.append(buf, static_cast<size_t>(n));
  }
  EXPECT_EQ(peer_got, "response");

  const std::string req = "request after EOF";
  ASSERT_TRUE(platform::WriteAllBlocking(peer.get(), req.data(), req.size(), &err));
  ASSERT_TRUE(platform::ShutdownWrite(peer.get(), &err));

  std::string forwarded;
  while (true) {
    rosetta::runsc::DownFrame f;
    ASSERT_TRUE(client.Recv(&f));
    if (f.stdin_eof())
      break;
    forwarded.append(f.stdin());
  }
  EXPECT_EQ(forwarded, req);
  SendExit(client, 0);
  int code = -1;
  ASSERT_TRUE(h.session.WaitFinished(&code, std::chrono::seconds(5)));
  EXPECT_EQ(code, 0);
}

TEST(EdgeSessionTest, BootstrapFgsReconnectFailurePhaseAndReceipt) {
  // 1. FGS request -> ACK -> lost stream -> replacement commits Start -> third gets AlreadyExists.
  {
    EdgeHarness h;
    h.Start({"list"});
    {
      TestGrpcAttachClient first(h.server.bound_port(), {"session-token"});
      rosetta::runsc::UpFrame fgs;
      fgs.mutable_start_supervisor();
      ASSERT_TRUE(first.Send(fgs));
      rosetta::runsc::DownFrame ack;
      ASSERT_TRUE(first.Recv(&ack));
      EXPECT_TRUE(ack.supervisor_start_result().success());
      EXPECT_FALSE(h.session.IsReady());
      first.Abort();
    }
    ASSERT_TRUE(h.session.WaitRetry(std::chrono::seconds(5)));
    EXPECT_FALSE(h.session.WaitFinished(nullptr, std::chrono::milliseconds(50)));

    TestGrpcAttachClient replacement(h.server.bound_port(), {"session-token"});
    SendConnected(replacement);
    rosetta::runsc::DownFrame start_f;
    ASSERT_TRUE(replacement.Recv(&start_f));
    EXPECT_TRUE(start_f.has_start());
    replacement.CloseSend();

    int code = -1;
    ASSERT_TRUE(h.session.WaitFinished(&code, std::chrono::seconds(5)));
    EXPECT_EQ(code, 1);

    TestGrpcAttachClient third(h.server.bound_port(), {"session-token"});
    rosetta::runsc::DownFrame dummy;
    int st = -1;
    EXPECT_FALSE(third.Recv(&dummy, &st));
    EXPECT_EQ(st, static_cast<int>(grpc::StatusCode::kAlreadyExists));
  }

  // 2. Bootstrap failure uses Error + Exit(1).
  {
    EdgeHarness h;
    h.Start({"list"});
    TestGrpcAttachClient c(h.server.bound_port(), {"session-token"});
    rosetta::runsc::UpFrame err_f;
    err_f.mutable_error()->set_message("binding denied");
    ASSERT_TRUE(c.Send(err_f));
    SendExit(c, 1);
    int code = -1;
    ASSERT_TRUE(h.session.WaitFinished(&code, std::chrono::seconds(5)));
    EXPECT_EQ(code, 1);
    EXPECT_EQ(h.stderr_data, "binding denied\n");
    EXPECT_FALSE(h.session.IsReady());
  }

  // 3. Rejects premature stdout, Exit(0), and empty UpFrame with INVALID_ARGUMENT.
  for (int kind = 0; kind < 3; ++kind) {
    EdgeHarness h;
    h.Start({"list"});
    TestGrpcAttachClient c(h.server.bound_port(), {"session-token"});
    rosetta::runsc::UpFrame bad;
    if (kind == 0)
      bad.set_stdout("premature");
    if (kind == 1)
      bad.mutable_exit()->set_code(0);
    ASSERT_TRUE(c.Send(bad));
    rosetta::runsc::DownFrame dummy;
    int st = -1;
    EXPECT_FALSE(c.Recv(&dummy, &st));
    EXPECT_EQ(st, static_cast<int>(grpc::StatusCode::kInvalidArgument));
    int code = -1;
    ASSERT_TRUE(h.session.WaitFinished(&code, std::chrono::seconds(5)));
    EXPECT_EQ(code, 1);
  }

  // 4. Business Start waits for positive AttachResult receipt (MarkAccepted).
  {
    EdgeHarness h;
    h.Start({"list"}, "", /*accepted=*/false);
    TestGrpcAttachClient c(h.server.bound_port(), {"session-token"});
    SendConnected(c);
    std::this_thread::sleep_for(std::chrono::milliseconds(80));
    EXPECT_FALSE(h.session.IsReady());
    h.session.MarkAccepted();
    rosetta::runsc::DownFrame start_f;
    ASSERT_TRUE(c.Recv(&start_f));
    EXPECT_TRUE(start_f.has_start());
    SendExit(c, 0);
    int code = -1;
    ASSERT_TRUE(h.session.WaitFinished(&code, std::chrono::seconds(5)));
    EXPECT_EQ(code, 0);
  }
}

}  // namespace
}  // namespace rose::runsc
