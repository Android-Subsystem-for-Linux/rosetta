#pragma once

#include <sys/types.h>

#include <condition_variable>
#include <cstddef>
#include <functional>
#include <memory>
#include <mutex>
#include <string>
#include <string_view>

#include "grpc/h2_server.hpp"
#include "platform/cancel.hpp"
#include "rosetta/runsc/runsc.pb.h"

namespace rose::runsc {

inline constexpr size_t kEdgeIoBufferBytes = 16 * 1024;

// Constant-time equality comparison for authentication tokens and MAC tags.
bool ConstantTimeEquals(std::string_view a, std::string_view b);

// Drives one authenticated RunscEdge gRPC session between host CLI and Android RoseProvider.
class EdgeSession {
 public:
  using StdinReader = std::function<ssize_t(void* buf, size_t cap, std::string* error)>;
  using OutputWriter = std::function<bool(const void* buf, size_t len, std::string* error)>;
  using CloseOutputFn = std::function<bool(std::string* error)>;
  using AbortInputFn = std::function<void()>;
  using StartSupervisorFn =
      std::function<bool(const std::shared_ptr<platform::CancelToken>& cancel, std::string* error)>;

  EdgeSession();

  void set_start(rosetta::runsc::Start start) {
    start_ = std::move(start);
  }
  void set_token(std::string token) {
    token_ = std::move(token);
  }
  const std::string& token() const {
    return token_;
  }
  void set_stdin_reader(StdinReader fn) {
    stdin_reader_ = std::move(fn);
  }
  void set_stdout_writer(OutputWriter fn) {
    stdout_writer_ = std::move(fn);
  }
  void set_stderr_writer(OutputWriter fn) {
    stderr_writer_ = std::move(fn);
  }
  void set_close_output(CloseOutputFn fn) {
    close_output_ = std::move(fn);
  }
  void set_abort_input(AbortInputFn fn) {
    abort_input_ = std::move(fn);
  }
  void set_start_supervisor(StartSupervisorFn fn) {
    start_supervisor_ = std::move(fn);
  }

  // Marks the positive AttachResult receipt so SupervisorConnected can commit Start.
  void MarkAccepted();

  bool IsReady() const;
  bool WaitFinished(int* code, std::chrono::milliseconds timeout);
  bool WaitRetry(std::chrono::milliseconds timeout);

  // Handles one incoming RunscEdge/Attach bidirectional gRPC stream.
  grpc::Status HandleAttach(grpc::AttachStream& stream);

  // Full host lifecycle: listens on 127.0.0.1:0, opens adb reverse, invokes content read attach,
  // handles pre-Start retries within 90s bootstrap deadline, and returns the terminal exit code.
  int Run(const std::shared_ptr<platform::CancelToken>& cancel, const std::string& serial);

 private:
  grpc::Status Claim(const std::vector<std::string>& tokens);
  void Release(int code, bool terminal, const std::string& err);
  void WriteStderrLine(std::string_view msg);

  rosetta::runsc::Start start_;
  std::string token_;
  StdinReader stdin_reader_;
  OutputWriter stdout_writer_;
  OutputWriter stderr_writer_;
  CloseOutputFn close_output_;
  AbortInputFn abort_input_;
  StartSupervisorFn start_supervisor_;

  mutable std::mutex mu_;
  std::condition_variable cv_;
  bool active_ = false;
  bool committed_ = false;
  bool terminal_ = false;
  bool accepted_ = false;
  bool ready_ = false;
  bool retry_pending_ = false;
  bool finished_ = false;
  int finished_code_ = 1;
};

}  // namespace rose::runsc
