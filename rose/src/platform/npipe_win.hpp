#pragma once

#include <sys/types.h>

#include <cstddef>
#include <cstdint>
#include <memory>
#include <string>

#include "platform/cancel.hpp"

namespace rose::platform {

bool IsRunningOnWindows();

// Message-mode Windows Named Pipe connection compatible with Docker CLI / go-winio.
class WinNamedPipeConn {
 public:
  explicit WinNamedPipeConn(int64_t handle);
  ~WinNamedPipeConn();

  WinNamedPipeConn(const WinNamedPipeConn&) = delete;
  WinNamedPipeConn& operator=(const WinNamedPipeConn&) = delete;

  ssize_t Read(void* buf, size_t cap, const std::shared_ptr<CancelToken>& cancel, bool* cancelled,
               std::string* error);
  bool WriteAll(const void* buf, size_t len, const std::shared_ptr<CancelToken>& cancel,
                std::string* error);
  // Sends a zero-length message (go-winio / Docker CLI half-close convention).
  bool CloseWrite(std::string* error);
  void Close();

 private:
  int64_t handle_ = -1;
};

// Message-mode Windows Named Pipe server (`D:P(A;;GA;;;OW)`, 64 KiB buffers).
class WinNamedPipeServer {
 public:
  static std::unique_ptr<WinNamedPipeServer> Listen(const std::string& pipe_path,
                                                    std::string* error);
  ~WinNamedPipeServer();

  WinNamedPipeServer(const WinNamedPipeServer&) = delete;
  WinNamedPipeServer& operator=(const WinNamedPipeServer&) = delete;

  std::unique_ptr<WinNamedPipeConn> Accept(const std::shared_ptr<CancelToken>& cancel,
                                           bool* cancelled, std::string* error);
  void Close();

 private:
  explicit WinNamedPipeServer(std::string pipe_path);
  int64_t CreatePipeInstance(bool first_instance, std::string* error);

  std::string pipe_path_;
  int64_t pending_handle_ = -1;
  int64_t stop_event_ = 0;
  bool closed_ = false;
};

}  // namespace rose::platform
