#include "docker/listener.hpp"

#include <absl/strings/str_replace.h>
#include <errno.h>
#include <sys/stat.h>
#include <unistd.h>

#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <string>

#include "platform/fd.hpp"
#include "platform/net.hpp"
#include "platform/npipe_win.hpp"

namespace rose::docker {

namespace {

class UnixConn : public LocalConn {
 public:
  explicit UnixConn(platform::UniqueFd fd) : fd_(std::move(fd)) {}
  ~UnixConn() override {
    Close();
  }

  ssize_t Read(void* buf, size_t cap, const std::shared_ptr<platform::CancelToken>& cancel,
               bool* cancelled, std::string* error) override {
    return platform::ReadCancelable(fd_.get(), buf, cap, cancel, cancelled, error);
  }

  bool WriteAll(const void* buf, size_t len, const std::shared_ptr<platform::CancelToken>& cancel,
                std::string* error) override {
    return platform::WriteAllCancelable(fd_.get(), buf, len, cancel, error);
  }

  void Close() override {
    fd_.Reset();
  }

 private:
  platform::UniqueFd fd_;
};

class UnixListener : public LocalListener {
 public:
  explicit UnixListener(platform::UniqueFd fd) : fd_(std::move(fd)) {}
  ~UnixListener() override {
    Close();
  }

  std::unique_ptr<LocalConn> Accept(const std::shared_ptr<platform::CancelToken>& cancel,
                                    bool* cancelled, std::string* error) override {
    auto conn = platform::AcceptSocket(fd_.get(), cancel, cancelled, error);
    if (!conn) {
      return nullptr;
    }
    return std::make_unique<UnixConn>(std::move(conn));
  }

  void Close() override {
    fd_.Reset();
  }

 private:
  platform::UniqueFd fd_;
};

class PipeConn : public LocalConn {
 public:
  explicit PipeConn(std::unique_ptr<platform::WinNamedPipeConn> conn) : conn_(std::move(conn)) {}
  ~PipeConn() override {
    Close();
  }

  ssize_t Read(void* buf, size_t cap, const std::shared_ptr<platform::CancelToken>& cancel,
               bool* cancelled, std::string* error) override {
    return conn_->Read(buf, cap, cancel, cancelled, error);
  }

  bool WriteAll(const void* buf, size_t len, const std::shared_ptr<platform::CancelToken>& cancel,
                std::string* error) override {
    return conn_->WriteAll(buf, len, cancel, error);
  }

  void Close() override {
    if (conn_) {
      conn_->Close();
    }
  }

 private:
  std::unique_ptr<platform::WinNamedPipeConn> conn_;
};

class PipeListener : public LocalListener {
 public:
  explicit PipeListener(std::unique_ptr<platform::WinNamedPipeServer> srv) : srv_(std::move(srv)) {}
  ~PipeListener() override {
    Close();
  }

  std::unique_ptr<LocalConn> Accept(const std::shared_ptr<platform::CancelToken>& cancel,
                                    bool* cancelled, std::string* error) override {
    auto conn = srv_->Accept(cancel, cancelled, error);
    if (!conn) {
      return nullptr;
    }
    return std::make_unique<PipeConn>(std::move(conn));
  }

  void Close() override {
    if (srv_) {
      srv_->Close();
    }
  }

 private:
  std::unique_ptr<platform::WinNamedPipeServer> srv_;
};

}  // namespace

bool LocalListener::DefaultAddress(std::string* address, std::string* error) {
  if (platform::IsRunningOnWindows()) {
    *address = R"(\\.\pipe\rosetta-docker)";
    return true;
  }
  const char* home = std::getenv("HOME");
  if (home == nullptr || home[0] == '\0') {
    if (error != nullptr) {
      *error = "$HOME is not defined";
    }
    return false;
  }
  *address = (std::filesystem::path(home) / ".rosetta" / "docker.sock").string();
  return true;
}

std::unique_ptr<LocalListener> LocalListener::Listen(const std::string& address,
                                                     std::string* endpoint, std::string* error) {
  if (platform::IsRunningOnWindows()) {
    const std::string prefix = R"(\\.\pipe\)";
    if (address.rfind(prefix, 0) != 0) {
      if (error != nullptr) {
        *error = R"(Windows 上 --socket 须为命名管道 \\.\pipe\<名字>，收到 ")" + address + "\"";
      }
      return nullptr;
    }
    auto srv = platform::WinNamedPipeServer::Listen(address, error);
    if (!srv) {
      return nullptr;
    }
    if (endpoint != nullptr) {
      *endpoint = "npipe:///" + absl::StrReplaceAll(address, {{"\\", "/"}});
    }
    return std::make_unique<PipeListener>(std::move(srv));
  }

  std::error_code ec;
  std::filesystem::path abs_path = std::filesystem::absolute(address, ec);
  if (ec) {
    if (error != nullptr) {
      *error = "解析路径失败: " + ec.message();
    }
    return nullptr;
  }
  abs_path = abs_path.lexically_normal();
  auto parent = abs_path.parent_path();
  if (!parent.empty()) {
    std::filesystem::create_directories(parent, ec);
    if (ec) {
      if (error != nullptr) {
        *error = "创建目录失败 " + parent.string() + ": " + ec.message();
      }
      return nullptr;
    }
    ::chmod(parent.c_str(), 0700);
  }

  auto fd = platform::ListenUnix(abs_path.string(), error);
  if (!fd) {
    return nullptr;
  }
  if (endpoint != nullptr) {
    *endpoint = "unix://" + abs_path.string();
  }
  return std::make_unique<UnixListener>(std::move(fd));
}

}  // namespace rose::docker
