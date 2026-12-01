#include "runsc/edge_session.hpp"

#include <chrono>
#include <string>
#include <thread>
#include <vector>

#include "adb/adb.hpp"
#include "platform/random.hpp"

namespace rose::runsc {

bool ConstantTimeEquals(std::string_view a, std::string_view b) {
  if (a.size() != b.size()) {
    return false;
  }
  unsigned char diff = 0;
  for (size_t i = 0; i < a.size(); ++i) {
    diff |= static_cast<unsigned char>(a[i]) ^ static_cast<unsigned char>(b[i]);
  }
  return diff == 0;
}

EdgeSession::EdgeSession() = default;

void EdgeSession::MarkAccepted() {
  std::lock_guard<std::mutex> lk(mu_);
  accepted_ = true;
  cv_.notify_all();
}

bool EdgeSession::IsReady() const {
  std::lock_guard<std::mutex> lk(mu_);
  return ready_;
}

bool EdgeSession::WaitFinished(int* code, std::chrono::milliseconds timeout) {
  std::unique_lock<std::mutex> lk(mu_);
  if (!cv_.wait_for(lk, timeout, [&]() { return finished_; })) {
    return false;
  }
  if (code != nullptr) {
    *code = finished_code_;
  }
  return true;
}

bool EdgeSession::WaitRetry(std::chrono::milliseconds timeout) {
  std::unique_lock<std::mutex> lk(mu_);
  if (!cv_.wait_for(lk, timeout, [&]() { return retry_pending_; })) {
    return false;
  }
  retry_pending_ = false;
  return true;
}

void EdgeSession::WriteStderrLine(std::string_view msg) {
  if (!stderr_writer_) {
    return;
  }
  std::string line(msg);
  line.push_back('\n');
  std::string ignored;
  stderr_writer_(line.data(), line.size(), &ignored);
}

grpc::Status EdgeSession::Claim(const std::vector<std::string>& tokens) {
  if (tokens.size() != 1 || !ConstantTimeEquals(tokens[0], token_)) {
    return grpc::Status::Error(grpc::StatusCode::kUnauthenticated, "runsc 接入令牌校验失败");
  }
  std::lock_guard<std::mutex> lk(mu_);
  if (committed_ || terminal_) {
    return grpc::Status::Error(grpc::StatusCode::kAlreadyExists, "runsc 接入会话已提交或结束");
  }
  if (active_) {
    return grpc::Status::Error(grpc::StatusCode::kAborted, "runsc 启动流仍被占用");
  }
  active_ = true;
  return grpc::Status::Ok();
}

void EdgeSession::Release(int code, bool terminal, const std::string& err) {
  bool became_terminal = false;
  {
    std::lock_guard<std::mutex> lk(mu_);
    active_ = false;
    became_terminal = terminal || committed_;
    terminal_ = became_terminal;
    if (became_terminal) {
      if (!finished_) {
        finished_ = true;
        finished_code_ = code;
      }
    } else {
      retry_pending_ = true;
    }
  }
  if (became_terminal && !err.empty()) {
    WriteStderrLine("runsc 接入流中断: " + err);
  }
  cv_.notify_all();
}

grpc::Status EdgeSession::HandleAttach(grpc::AttachStream& stream) {
  auto claim_status = Claim(stream.tokens());
  if (!claim_status.ok()) {
    return claim_status;
  }

  int code = 1;
  bool terminal = false;
  std::string release_err;
  std::thread input_thread;

  auto cleanup = [&]() {
    if (input_thread.joinable()) {
      input_thread.join();
    }
    Release(code, terminal, release_err);
  };

  bool started = false;
  bool failed = false;
  bool start_rejected = false;
  bool stdout_closed = false;

  while (true) {
    rosetta::runsc::UpFrame frame;
    std::string recv_err;
    if (!stream.Recv(&frame, &recv_err)) {
      release_err = recv_err.empty() ? "EOF" : recv_err;
      cleanup();
      return grpc::Status::Error(grpc::StatusCode::kUnavailable, release_err);
    }

    // Only transport loss before the first Start attempt permits a replacement stream.
    terminal = true;
    switch (frame.kind_case()) {
      case rosetta::runsc::UpFrame::kStartSupervisor: {
        if (started || failed || start_rejected) {
          release_err = "runsc 启动请求阶段非法";
          cleanup();
          return grpc::Status::Error(grpc::StatusCode::kInvalidArgument, release_err);
        }
        rosetta::runsc::DownFrame down;
        auto* res = down.mutable_supervisor_start_result();
        res->set_success(true);
        std::string start_err;
        if (start_supervisor_ && !start_supervisor_(stream.cancel_token(), &start_err)) {
          res->set_success(false);
          res->set_error(start_err);
          start_rejected = true;
        }
        terminal = false;
        std::string send_err;
        if (!stream.Send(down, &send_err)) {
          release_err = send_err;
          cleanup();
          return grpc::Status::Error(grpc::StatusCode::kUnavailable, send_err);
        }
        break;
      }

      case rosetta::runsc::UpFrame::kSupervisorConnected: {
        if (started || failed || start_rejected) {
          release_err = "runsc SupervisorConnected 阶段非法";
          cleanup();
          return grpc::Status::Error(grpc::StatusCode::kInvalidArgument, release_err);
        }
        auto stream_cancel = stream.cancel_token();
        auto reg = stream_cancel->OnCancel([this]() {
          std::lock_guard<std::mutex> lk(mu_);
          cv_.notify_all();
        });
        {
          std::unique_lock<std::mutex> lk(mu_);
          cv_.wait(lk, [&]() { return accepted_ || stream_cancel->IsCancelled(); });
          if (!accepted_) {
            terminal = false;
            release_err = "context canceled";
            lk.unlock();
            reg.Reset();
            cleanup();
            return grpc::Status::Error(grpc::StatusCode::kCancelled, release_err);
          }
          committed_ = true;
          ready_ = true;
        }
        reg.Reset();
        started = true;
        cv_.notify_all();

        rosetta::runsc::DownFrame down;
        *down.mutable_start() = start_;
        std::string send_err;
        if (!stream.Send(down, &send_err)) {
          release_err = send_err;
          cleanup();
          return grpc::Status::Error(grpc::StatusCode::kUnavailable, send_err);
        }

        input_thread = std::thread([this, &stream]() {
          std::vector<char> buf(kEdgeIoBufferBytes);
          while (true) {
            std::string read_err;
            ssize_t n = 0;
            if (stdin_reader_) {
              n = stdin_reader_(buf.data(), buf.size(), &read_err);
            }
            if (n > 0) {
              rosetta::runsc::DownFrame chunk;
              chunk.set_stdin(buf.data(), static_cast<size_t>(n));
              std::string send_err;
              if (!stream.Send(chunk, &send_err)) {
                return;
              }
              continue;
            }
            if (n < 0) {
              if (abort_input_) {
                abort_input_();
                return;
              }
            }
            rosetta::runsc::DownFrame eof;
            eof.set_stdin_eof(true);
            std::string ignored;
            stream.Send(eof, &ignored);
            return;
          }
        });
        break;
      }

      case rosetta::runsc::UpFrame::kStdout: {
        if (!started || stdout_closed) {
          release_err = "runsc stdout 阶段非法";
          cleanup();
          return grpc::Status::Error(grpc::StatusCode::kInvalidArgument, release_err);
        }
        std::string write_err;
        if (stdout_writer_ &&
            !stdout_writer_(frame.stdout().data(), frame.stdout().size(), &write_err)) {
          release_err = write_err;
          cleanup();
          return grpc::Status::Error(grpc::StatusCode::kInternal, write_err);
        }
        break;
      }

      case rosetta::runsc::UpFrame::kStdoutEof: {
        if (!started || stdout_closed || !close_output_ || !frame.stdout_eof()) {
          release_err = "runsc stdout_eof 阶段非法";
          cleanup();
          return grpc::Status::Error(grpc::StatusCode::kInvalidArgument, release_err);
        }
        stdout_closed = true;
        std::string close_err;
        if (!close_output_(&close_err)) {
          release_err = close_err;
          cleanup();
          return grpc::Status::Error(grpc::StatusCode::kInternal, close_err);
        }
        break;
      }

      case rosetta::runsc::UpFrame::kStderr: {
        if (!started) {
          release_err = "runsc 启动期间收到 stderr";
          cleanup();
          return grpc::Status::Error(grpc::StatusCode::kInvalidArgument, release_err);
        }
        std::string write_err;
        if (stderr_writer_ &&
            !stderr_writer_(frame.stderr().data(), frame.stderr().size(), &write_err)) {
          release_err = write_err;
          cleanup();
          return grpc::Status::Error(grpc::StatusCode::kInternal, write_err);
        }
        break;
      }

      case rosetta::runsc::UpFrame::kError: {
        if (frame.error().message().empty()) {
          release_err = "runsc 错误消息为空";
          cleanup();
          return grpc::Status::Error(grpc::StatusCode::kInvalidArgument, release_err);
        }
        std::string line = frame.error().message() + "\n";
        std::string write_err;
        if (stderr_writer_ && !stderr_writer_(line.data(), line.size(), &write_err)) {
          release_err = write_err;
          cleanup();
          return grpc::Status::Error(grpc::StatusCode::kInternal, write_err);
        }
        failed = true;
        break;
      }

      case rosetta::runsc::UpFrame::kExit: {
        if ((!started || failed || (close_output_ && !stdout_closed)) && frame.exit().code() == 0) {
          release_err = "runsc 启动失败或错误之后收到成功退出码";
          cleanup();
          return grpc::Status::Error(grpc::StatusCode::kInvalidArgument, release_err);
        }
        code = frame.exit().code();
        release_err.clear();
        cleanup();
        return grpc::Status::Ok();
      }

      case rosetta::runsc::UpFrame::KIND_NOT_SET:
      default:
        release_err = "runsc 收到空的输出消息";
        cleanup();
        return grpc::Status::Error(grpc::StatusCode::kInvalidArgument, release_err);
    }
    terminal = failed;
  }
}

int EdgeSession::Run(const std::shared_ptr<platform::CancelToken>& cancel,
                     const std::string& serial) {
  std::string err;
  auto tok = platform::RandomTokenHex(&err);
  if (!tok.has_value()) {
    WriteStderrLine("runsc 令牌失败: " + err);
    return 1;
  }
  token_ = *tok;

  adb::ReverseBridge bridge(serial);
  start_supervisor_ = [&bridge](const std::shared_ptr<platform::CancelToken>& c, std::string* e) {
    return bridge.device().StartSupervisor(c, e);
  };

  grpc::Server server;
  if (!server.Start(0, [this](grpc::AttachStream& s) { return HandleAttach(s); }, &err)) {
    WriteStderrLine("runsc 监听失败: " + err);
    return 1;
  }

  auto bootstrap_cancel = cancel ? cancel->CreateChild() : platform::CancelToken::Create();
  const auto bootstrap_deadline = std::chrono::steady_clock::now() + std::chrono::seconds(90);

  if (!bridge.Open(bootstrap_cancel, server.bound_port(), &err)) {
    WriteStderrLine("runsc adb 接入失败: " + err);
    server.Stop();
    return 1;
  }

  struct BridgeCleanup {
    const adb::ReverseBridge& bridge;
    EdgeSession* session;
    ~BridgeCleanup() {
      std::string close_err;
      if (!bridge.Close(&close_err)) {
        session->WriteStderrLine("runsc 隧道释放失败: " + close_err);
      }
    }
  } bridge_cleanup{bridge, this};

  if (!bridge.Attach(bootstrap_cancel, token_, &err)) {
    WriteStderrLine("runsc 引导失败: " + err);
    server.Stop();
    return 1;
  }
  MarkAccepted();

  auto cancel_reg = cancel ? cancel->OnCancel([this]() {
    std::lock_guard<std::mutex> lk(mu_);
    cv_.notify_all();
  })
                           : platform::CancelToken::Registration();

  // Bootstrap loop: wait for Start commitment (ready_), terminal completion, or pre-Start retry.
  while (true) {
    bool is_ready = false;
    bool is_finished = false;
    int exit_code = 1;
    bool should_retry = false;
    {
      std::unique_lock<std::mutex> lk(mu_);
      cv_.wait_until(lk, bootstrap_deadline, [&]() {
        return ready_ || finished_ || retry_pending_ || (cancel && cancel->IsCancelled());
      });
      is_ready = ready_;
      is_finished = finished_;
      exit_code = finished_code_;
      if (retry_pending_) {
        should_retry = true;
        retry_pending_ = false;
      }
    }
    if (is_ready) {
      break;
    }
    if (is_finished) {
      server.GracefulStop();
      return exit_code;
    }
    if (cancel && cancel->IsCancelled()) {
      WriteStderrLine("runsc 回拨未接入: context canceled");
      server.Stop();
      return 1;
    }
    if (std::chrono::steady_clock::now() >= bootstrap_deadline) {
      WriteStderrLine("runsc 回拨未接入: context deadline exceeded");
      server.Stop();
      return 1;
    }
    if (should_retry) {
      auto retry_until = std::min(
          bootstrap_deadline, std::chrono::steady_clock::now() + std::chrono::milliseconds(250));
      {
        std::unique_lock<std::mutex> lk(mu_);
        cv_.wait_until(lk, retry_until,
                       [&]() { return ready_ || finished_ || (cancel && cancel->IsCancelled()); });
        if (ready_) {
          break;
        }
        if (finished_) {
          int c = finished_code_;
          lk.unlock();
          server.GracefulStop();
          return c;
        }
      }
      if ((cancel && cancel->IsCancelled()) ||
          std::chrono::steady_clock::now() >= bootstrap_deadline) {
        WriteStderrLine("runsc 回拨未接入: context deadline exceeded");
        server.Stop();
        return 1;
      }
      std::string reattach_err;
      if (!bridge.Attach(bootstrap_cancel, token_, &reattach_err)) {
        if (IsReady()) {
          break;
        }
        WriteStderrLine("runsc 重新接入失败: " + reattach_err);
        server.Stop();
        return 1;
      }
    }
  }

  // Command committed: wait for terminal Exit or user cancellation.
  int exit_code = 1;
  {
    std::unique_lock<std::mutex> lk(mu_);
    cv_.wait(lk, [&]() { return finished_ || (cancel && cancel->IsCancelled()); });
    if (finished_) {
      exit_code = finished_code_;
    } else {
      lk.unlock();
      server.Stop();
      return 1;
    }
  }
  server.GracefulStop();
  return exit_code;
}

}  // namespace rose::runsc
