#include "docker/docker_cmd.hpp"

#include <absl/strings/str_join.h>

#include <atomic>
#include <chrono>
#include <iostream>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "adb/adb.hpp"
#include "cli/flags.hpp"
#include "docker/listener.hpp"
#include "http/h2_client.hpp"
#include "platform/cancel.hpp"
#include "platform/process.hpp"

namespace rose::docker {

namespace {

constexpr const char* kDockerTunnelRemote = "localabstract:com.github.rosetta.app.docker";
constexpr const char* kDockerUsage =
    "rose docker [--socket <本机地址>] [--context <名字>]\n"
    "在本机地址上提供设备 Docker Engine 的 API，并让同名 docker context 指向它，直到中断。\n"
    R"(Unix 上缺省监听 ~/.rosetta/docker.sock，Windows 上缺省监听 \\.\pipe\rosetta-docker。)";

std::string Trim(std::string_view s) {
  while (!s.empty() &&
         (s.front() == ' ' || s.front() == '\t' || s.front() == '\r' || s.front() == '\n')) {
    s.remove_prefix(1);
  }
  while (!s.empty() &&
         (s.back() == ' ' || s.back() == '\t' || s.back() == '\r' || s.back() == '\n')) {
    s.remove_suffix(1);
  }
  return std::string(s);
}

bool ConfigureDockerContext(const std::shared_ptr<platform::CancelToken>& cancel,
                            const std::string& context_name, const std::string& serial,
                            const std::string& endpoint, std::string* error) {
  auto inspect = platform::RunProcess({"docker", "context", "inspect", context_name},
                                      std::chrono::milliseconds(10000), cancel,
                                      /*merge_stderr=*/true);
  const std::string action =
      (inspect.spawn_error.empty() && inspect.exited && inspect.exit_code == 0) ? "update"
                                                                                : "create";
  auto res = platform::RunProcess({"docker", "context", action, context_name, "--description",
                                   "Rosetta on " + serial, "--docker", "host=" + endpoint},
                                  std::chrono::milliseconds(10000), cancel, /*merge_stderr=*/true);
  if (!res.spawn_error.empty() || res.cancelled || res.timed_out || !res.exited ||
      res.exit_code != 0) {
    if (error != nullptr) {
      std::string reason = !res.spawn_error.empty()
                               ? res.spawn_error
                               : ("exit status " + std::to_string(res.exit_code));
      *error = "docker context " + action + " " + context_name + ": " + reason + ": " +
               Trim(res.stdout_data);
    }
    return false;
  }
  return true;
}

bool RelayOverPool(const std::shared_ptr<platform::CancelToken>& cancel, http::H2ConnectPool* pool,
                   std::unique_ptr<LocalConn> conn, std::string* error, bool* dial_failed) {
  if (dial_failed != nullptr) {
    *dial_failed = false;
  }
  auto conn_cancel = cancel ? cancel->CreateChild() : platform::CancelToken::Create();
  auto close_reg = conn_cancel->OnCancel([raw = conn.get()]() { raw->Close(); });

  std::string err;
  auto stream = pool->OpenConnect("docker:80", conn_cancel, &err);
  if (!stream) {
    if (dial_failed != nullptr) {
      *dial_failed = true;
    }
    if (error != nullptr) {
      *error = err;
    }
    conn_cancel->Cancel();
    return false;
  }

  if (stream->status_code() != 200) {
    std::string body;
    char buf[1024];
    while (body.size() < 4096) {
      ssize_t n = stream->Read(buf, std::min<size_t>(sizeof(buf), 4096 - body.size()), conn_cancel,
                               nullptr);
      if (n <= 0) {
        break;
      }
      body.append(buf, static_cast<size_t>(n));
    }
    if (error != nullptr) {
      *error = "设备拒绝隧道: " + std::to_string(stream->status_code()) + ": " + Trim(body);
    }
    stream->Close();
    conn_cancel->Cancel();
    return false;
  }

  // Pump local client -> HTTP/2 CONNECT request body; EOF half-closes only request direction.
  std::thread uplink([conn_ptr = conn.get(), stream, conn_cancel]() {
    char buf[32768];
    while (!conn_cancel->IsCancelled()) {
      bool cancelled = false;
      std::string read_err;
      ssize_t n = conn_ptr->Read(buf, sizeof(buf), conn_cancel, &cancelled, &read_err);
      if (n > 0) {
        std::string write_err;
        if (!stream->WriteAll(buf, static_cast<size_t>(n), conn_cancel, &write_err)) {
          break;
        }
        continue;
      }
      break;
    }
    stream->CloseWrite();
  });

  // Pump HTTP/2 CONNECT response body -> local client until dockerd closes the stream.
  char buf[32768];
  while (!conn_cancel->IsCancelled()) {
    std::string read_err;
    ssize_t n = stream->Read(buf, sizeof(buf), conn_cancel, &read_err);
    if (n > 0) {
      std::string write_err;
      if (!conn->WriteAll(buf, static_cast<size_t>(n), conn_cancel, &write_err)) {
        break;
      }
      continue;
    }
    break;
  }

  stream->Close();
  conn_cancel->Cancel();
  conn->Close();
  if (uplink.joinable()) {
    uplink.join();
  }
  close_reg.Reset();
  return true;
}

}  // namespace

bool RelayConnection(const std::shared_ptr<platform::CancelToken>& cancel, uint16_t h2_port,
                     std::unique_ptr<LocalConn> conn, std::string* error, bool* dial_failed) {
  http::H2ConnectPool pool(h2_port);
  return RelayOverPool(cancel, &pool, std::move(conn), error, dial_failed);
}

int Run(const std::vector<std::string>& args, const std::string& serial,
        std::ostream* stdout_stream, std::ostream* stderr_stream) {
  std::string default_addr;
  std::string err;
  if (!LocalListener::DefaultAddress(&default_addr, &err)) {
    *stderr_stream << "rose docker: " << err << "\n";
    return 1;
  }

  std::string socket_addr = default_addr;
  std::string context_name = "rosetta";
  cli::FlagSet flags("rose docker");
  flags.AddString("socket", &socket_addr, "本机 `地址`：Unix socket 路径或 Windows 命名管道");
  flags.AddString("context", &context_name, "指向该地址的 docker context `名字`");

  std::vector<std::string> rest;
  auto status = flags.Parse(args, kDockerUsage, stdout_stream, &rest, &err);
  if (status == cli::ParseStatus::kHelp) {
    return 0;
  }
  if (status == cli::ParseStatus::kError) {
    *stderr_stream << err << "\n";
    return 2;
  }
  if (!rest.empty()) {
    *stderr_stream << "rose docker: 多余的参数 [" << absl::StrJoin(rest, " ") << "]\n";
    return 2;
  }

  platform::SignalScope signals;
  auto root_cancel = signals.token();

  adb::Device device(serial);
  if (!device.Resolve(root_cancel, &err)) {
    *stderr_stream << "rose docker: " << err << "\n";
    return 1;
  }
  if (!device.StartSupervisor(root_cancel, &err)) {
    *stderr_stream << "rose docker: " << err << "\n";
    return 1;
  }
  uint16_t forward_port = 0;
  if (!device.Forward(root_cancel, kDockerTunnelRemote, &forward_port, &err)) {
    *stderr_stream << "rose docker: " << err << "\n";
    return 1;
  }

  struct ForwardCleanup {
    const adb::Device& dev;
    uint16_t port;
    std::ostream* err_out;
    ~ForwardCleanup() {
      std::string rm_err;
      if (!dev.RemoveForward(port, &rm_err)) {
        *err_out << "rose docker: " << rm_err << "\n";
      }
    }
  } cleanup{device, forward_port, stderr_stream};

  std::string endpoint;
  auto listener = LocalListener::Listen(socket_addr, &endpoint, &err);
  if (!listener) {
    *stderr_stream << "rose docker: " << err << "\n";
    return 1;
  }

  auto lifetime = root_cancel->CreateChild();
  auto close_listener = lifetime->OnCancel([raw = listener.get()]() { raw->Close(); });

  if (!ConfigureDockerContext(root_cancel, context_name, device.serial(), endpoint, &err)) {
    lifetime->Cancel();
    *stderr_stream << "rose docker: " << err << "\n";
    return 1;
  }

  *stdout_stream << "docker --context " << context_name
                 << " ...  或  export DOCKER_HOST=" << endpoint << "\n";
  stdout_stream->flush();

  http::H2ConnectPool pool(forward_port);
  std::mutex threads_mu;
  std::vector<std::thread> workers;
  std::mutex stderr_mu;

  int exit_code = 0;
  while (!lifetime->IsCancelled()) {
    bool cancelled = false;
    std::string accept_err;
    auto conn = listener->Accept(lifetime, &cancelled, &accept_err);
    if (!conn) {
      if (cancelled || lifetime->IsCancelled()) {
        break;
      }
      *stderr_stream << "rose docker: " << accept_err << "\n";
      exit_code = 1;
      break;
    }
    auto shared_conn = std::shared_ptr<LocalConn>(std::move(conn));
    std::lock_guard<std::mutex> lk(threads_mu);
    workers.emplace_back([lifetime, &pool, &device, &stderr_mu, stderr_stream, shared_conn]() {
      // Transfer ownership into a unique_ptr via aliasing wrapper isn't needed; relay directly:
      std::string relay_err;
      bool dial_failed = false;
      class SharedConnAdapter : public LocalConn {
       public:
        explicit SharedConnAdapter(std::shared_ptr<LocalConn> inner) : inner_(std::move(inner)) {}
        ssize_t Read(void* buf, size_t cap, const std::shared_ptr<platform::CancelToken>& cancel,
                     bool* cancelled, std::string* error) override {
          return inner_->Read(buf, cap, cancel, cancelled, error);
        }
        bool WriteAll(const void* buf, size_t len,
                      const std::shared_ptr<platform::CancelToken>& cancel,
                      std::string* error) override {
          return inner_->WriteAll(buf, len, cancel, error);
        }
        void Close() override {
          inner_->Close();
        }

       private:
        std::shared_ptr<LocalConn> inner_;
      };
      if (!RelayOverPool(lifetime, &pool, std::make_unique<SharedConnAdapter>(shared_conn),
                         &relay_err, &dial_failed)) {
        if (!lifetime->IsCancelled()) {
          std::lock_guard<std::mutex> elk(stderr_mu);
          *stderr_stream << "rose docker: " << relay_err << "\n";
          if (dial_failed) {
            std::string start_err;
            if (!device.StartSupervisor(lifetime, &start_err)) {
              *stderr_stream << "rose docker: " << start_err << "\n";
            }
          }
        }
      }
    });
  }

  // Ordered shutdown: cancel connections -> close listener -> join workers -> close pool -> remove
  // forward.
  lifetime->Cancel();
  listener->Close();
  for (auto& t : workers) {
    if (t.joinable()) {
      t.join();
    }
  }
  pool.CloseAll();
  close_listener.Reset();
  return exit_code;
}

}  // namespace rose::docker
