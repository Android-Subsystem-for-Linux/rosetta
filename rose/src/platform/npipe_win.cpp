#include "platform/npipe_win.hpp"

#include <algorithm>
#include <cstdint>
#include <string>
#include <vector>

#include "platform/npipe_win_nt.h"

namespace rose::platform {

namespace {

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

bool WaitWithCancel(int64_t handle, void* ov, int64_t event_handle, int64_t stop_event,
                    const std::shared_ptr<CancelToken>& cancel, uint32_t* transferred, bool* eof,
                    bool* cancelled, std::string* error) {
  int64_t cancel_event = rose_nt_create_event_manual();
  CancelToken::Registration reg;
  if (cancel && cancel_event != 0) {
    reg = cancel->OnCancel([cancel_event]() { rose_nt_set_event(cancel_event); });
    if (cancel->IsCancelled()) {
      rose_nt_set_event(cancel_event);
    }
  }
  uint32_t n = 0;
  int is_eof = 0;
  int is_cancelled = 0;
  uint32_t err = 0;
  int ok = rose_nt_wait_overlapped(handle, ov, event_handle, stop_event, cancel_event, &n, &is_eof,
                                   &is_cancelled, &err);
  reg.Reset();
  rose_nt_close_handle(cancel_event);
  if (transferred != nullptr) {
    *transferred = n;
  }
  if (eof != nullptr) {
    *eof = (is_eof != 0);
  }
  if (cancelled != nullptr) {
    *cancelled = (is_cancelled != 0);
  }
  if (ok == 0 && err != 0 && error != nullptr) {
    *error = "GetOverlappedResult failed: " + std::to_string(err);
  }
  return ok != 0;
}

}  // namespace

bool IsRunningOnWindows() {
  return rose_nt_is_windows() != 0;
}

WinNamedPipeConn::WinNamedPipeConn(int64_t handle) : handle_(handle) {}

WinNamedPipeConn::~WinNamedPipeConn() {
  Close();
}

void WinNamedPipeConn::Close() {
  if (handle_ != -1 && handle_ != 0) {
    rose_nt_disconnect_and_close_pipe(handle_);
    handle_ = -1;
  }
}

ssize_t WinNamedPipeConn::Read(void* buf, size_t cap, const std::shared_ptr<CancelToken>& cancel,
                               bool* cancelled, std::string* error) {
  if (cancelled != nullptr) {
    *cancelled = false;
  }
  if (handle_ == -1 || handle_ == 0) {
    return 0;
  }
  int64_t event = rose_nt_create_event_manual();
  if (event == 0) {
    if (error != nullptr) {
      *error = "CreateEvent failed";
    }
    return -1;
  }
  std::vector<uint8_t> ov(rose_nt_overlapped_size(), 0);
  uint32_t got = 0;
  int pending = 0;
  int eof = 0;
  int was_cancelled = 0;
  uint32_t err = 0;
  uint32_t to_read = static_cast<uint32_t>(std::min<size_t>(cap, 0x7FFFFFFFu));
  int ok = rose_nt_read_file_async(handle_, buf, to_read, event, ov.data(), &got, &pending, &eof,
                                   &was_cancelled, &err);
  if (ok == 0) {
    rose_nt_close_handle(event);
    if (was_cancelled != 0) {
      if (cancelled != nullptr) {
        *cancelled = true;
      }
    } else if (error != nullptr) {
      *error = "ReadFile failed: " + std::to_string(err);
    }
    return -1;
  }
  if (pending != 0) {
    bool is_eof = false;
    bool done =
        WaitWithCancel(handle_, ov.data(), event, 0, cancel, &got, &is_eof, cancelled, error);
    rose_nt_close_handle(event);
    if (!done) {
      return -1;
    }
    return is_eof ? 0 : static_cast<ssize_t>(got);
  }
  rose_nt_close_handle(event);
  return (eof != 0) ? 0 : static_cast<ssize_t>(got);
}

bool WinNamedPipeConn::WriteAll(const void* buf, size_t len,
                                const std::shared_ptr<CancelToken>& cancel, std::string* error) {
  if (handle_ == -1 || handle_ == 0) {
    if (error != nullptr) {
      *error = "pipe closed";
    }
    return false;
  }
  const auto* ptr = static_cast<const char*>(buf);
  size_t written = 0;
  std::vector<uint8_t> ov(rose_nt_overlapped_size(), 0);
  while (written < len) {
    int64_t event = rose_nt_create_event_manual();
    if (event == 0) {
      if (error != nullptr) {
        *error = "CreateEvent failed";
      }
      return false;
    }
    uint32_t chunk = static_cast<uint32_t>(std::min<size_t>(len - written, kPipeBufferSize));
    uint32_t n = 0;
    int pending = 0;
    uint32_t err = 0;
    int ok = rose_nt_write_file_async(handle_, ptr + written, chunk, event, ov.data(), &n, &pending,
                                      &err);
    if (ok == 0) {
      rose_nt_close_handle(event);
      if (error != nullptr) {
        *error = "WriteFile failed: " + std::to_string(err);
      }
      return false;
    }
    if (pending != 0) {
      bool is_eof = false;
      bool is_cancelled = false;
      bool done =
          WaitWithCancel(handle_, ov.data(), event, 0, cancel, &n, &is_eof, &is_cancelled, error);
      rose_nt_close_handle(event);
      if (!done || is_eof) {
        if (is_cancelled && error != nullptr && error->empty()) {
          *error = "cancelled";
        }
        return false;
      }
    } else {
      rose_nt_close_handle(event);
    }
    written += n;
  }
  return true;
}

bool WinNamedPipeConn::CloseWrite(std::string* error) {
  if (handle_ == -1 || handle_ == 0) {
    return true;
  }
  int64_t event = rose_nt_create_event_manual();
  if (event == 0) {
    if (error != nullptr) {
      *error = "CreateEvent failed";
    }
    return false;
  }
  std::vector<uint8_t> ov(rose_nt_overlapped_size(), 0);
  uint32_t n = 0;
  int pending = 0;
  uint32_t err = 0;
  int ok = rose_nt_write_file_async(handle_, "", 0, event, ov.data(), &n, &pending, &err);
  if (ok == 0) {
    rose_nt_close_handle(event);
    if (error != nullptr) {
      *error = "WriteFile(0) failed: " + std::to_string(err);
    }
    return false;
  }
  if (pending != 0) {
    bool is_eof = false;
    bool is_cancelled = false;
    bool done =
        WaitWithCancel(handle_, ov.data(), event, 0, nullptr, &n, &is_eof, &is_cancelled, error);
    rose_nt_close_handle(event);
    return done;
  }
  rose_nt_close_handle(event);
  return true;
}

WinNamedPipeServer::WinNamedPipeServer(std::string pipe_path) : pipe_path_(std::move(pipe_path)) {}

WinNamedPipeServer::~WinNamedPipeServer() {
  Close();
}

int64_t WinNamedPipeServer::CreatePipeInstance(bool first_instance, std::string* error) {
  auto wpath = Utf8ToUtf16Z(pipe_path_);
  uint32_t err = 0;
  int64_t h =
      rose_nt_create_named_pipe(wpath.data(), first_instance ? 1 : 0, kPipeBufferSize, &err);
  if (h < 0 && error != nullptr) {
    *error = "CreateNamedPipe(" + pipe_path_ + ") failed: " + std::to_string(err);
  }
  return h;
}

std::unique_ptr<WinNamedPipeServer> WinNamedPipeServer::Listen(const std::string& pipe_path,
                                                               std::string* error) {
  if (!IsRunningOnWindows()) {
    if (error != nullptr) {
      *error = "Windows named pipes are only supported on Windows";
    }
    return nullptr;
  }
  std::unique_ptr<WinNamedPipeServer> srv(new WinNamedPipeServer(pipe_path));
  srv->stop_event_ = rose_nt_create_event_manual();
  if (srv->stop_event_ == 0) {
    if (error != nullptr) {
      *error = "CreateEvent failed";
    }
    return nullptr;
  }
  srv->pending_handle_ = srv->CreatePipeInstance(/*first_instance=*/true, error);
  if (srv->pending_handle_ < 0) {
    return nullptr;
  }
  return srv;
}

std::unique_ptr<WinNamedPipeConn> WinNamedPipeServer::Accept(
    const std::shared_ptr<CancelToken>& cancel, bool* cancelled, std::string* error) {
  if (cancelled != nullptr) {
    *cancelled = false;
  }
  if (closed_) {
    if (cancelled != nullptr) {
      *cancelled = true;
    }
    return nullptr;
  }
  int64_t handle = pending_handle_;
  pending_handle_ = -1;
  if (handle < 0) {
    handle = CreatePipeInstance(/*first_instance=*/false, error);
    if (handle < 0) {
      return nullptr;
    }
  }

  int64_t event = rose_nt_create_event_manual();
  if (event == 0) {
    rose_nt_close_handle(handle);
    if (error != nullptr) {
      *error = "CreateEvent failed";
    }
    return nullptr;
  }
  std::vector<uint8_t> ov(rose_nt_overlapped_size(), 0);
  uint32_t err = 0;
  int rc = rose_nt_connect_named_pipe(handle, event, ov.data(), &err);
  if (rc < 0) {
    rose_nt_close_handle(event);
    rose_nt_close_handle(handle);
    if (error != nullptr) {
      *error = "ConnectNamedPipe failed: " + std::to_string(err);
    }
    return nullptr;
  }
  if (rc == 0) {
    uint32_t ignored = 0;
    bool is_eof = false;
    bool done = WaitWithCancel(handle, ov.data(), event, stop_event_, cancel, &ignored, &is_eof,
                               cancelled, error);
    rose_nt_close_handle(event);
    if (!done) {
      rose_nt_close_handle(handle);
      return nullptr;
    }
  } else {
    rose_nt_close_handle(event);
  }

  std::string next_err;
  pending_handle_ = CreatePipeInstance(/*first_instance=*/false, &next_err);
  return std::make_unique<WinNamedPipeConn>(handle);
}

void WinNamedPipeServer::Close() {
  closed_ = true;
  if (stop_event_ != 0) {
    rose_nt_set_event(stop_event_);
  }
  if (pending_handle_ != -1 && pending_handle_ != 0) {
    rose_nt_cancel_io(pending_handle_, nullptr);
    rose_nt_close_handle(pending_handle_);
    pending_handle_ = -1;
  }
  if (stop_event_ != 0) {
    rose_nt_close_handle(stop_event_);
    stop_event_ = 0;
  }
}

}  // namespace rose::platform
