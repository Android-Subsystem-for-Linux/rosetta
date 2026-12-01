#include "runsc/cmd_port_forward.hpp"

#include <sys/socket.h>

#include <chrono>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "adb/adb.hpp"
#include "platform/fd.hpp"
#include "platform/net.hpp"
#include "runsc/edge_session.hpp"

namespace rose::runsc {

namespace {

int RelaySocket(const std::shared_ptr<platform::CancelToken>& parent_cancel,
                const std::string& serial, const rosetta::runsc::Start& start,
                platform::UniqueFd socket, std::ostream* stderr_stream, std::mutex* stderr_mu) {
  auto cancel = parent_cancel ? parent_cancel->CreateChild() : platform::CancelToken::Create();
  int raw_fd = socket.get();
  auto close_reg = cancel->OnCancel([raw_fd]() { ::shutdown(raw_fd, SHUT_RDWR); });

  EdgeSession session;
  session.set_start(start);
  session.set_stdin_reader([raw_fd, cancel](void* buf, size_t cap, std::string* err) -> ssize_t {
    bool cancelled = false;
    ssize_t n = platform::ReadCancelable(raw_fd, buf, cap, cancel, &cancelled, err);
    if (n < 0 && cancelled) {
      return 0;
    }
    return n;
  });
  session.set_stdout_writer([raw_fd, cancel](const void* buf, size_t len, std::string* err) {
    return platform::WriteAllCancelable(raw_fd, buf, len, cancel, err);
  });
  session.set_stderr_writer([stderr_stream, stderr_mu](const void* buf, size_t len, std::string*) {
    if (stderr_mu != nullptr) {
      std::lock_guard<std::mutex> lk(*stderr_mu);
      stderr_stream->write(static_cast<const char*>(buf), static_cast<std::streamsize>(len));
      stderr_stream->flush();
    } else {
      stderr_stream->write(static_cast<const char*>(buf), static_cast<std::streamsize>(len));
      stderr_stream->flush();
    }
    return true;
  });
  session.set_close_output(
      [raw_fd](std::string* err) { return platform::ShutdownWrite(raw_fd, err); });
  session.set_abort_input([cancel]() { cancel->Cancel(); });

  int code = session.Run(cancel, serial);
  cancel->Cancel();
  close_reg.Reset();
  socket.Reset();
  return code;
}

}  // namespace

int RunPortForward(const std::shared_ptr<platform::CancelToken>& cancel, const std::string& serial,
                   const PortForwardConfig& config, const rosetta::runsc::Start& start,
                   std::ostream* stdout_stream, std::ostream* stderr_stream) {
  adb::Device device(serial);
  std::string err;
  if (!device.Resolve(cancel, &err)) {
    *stderr_stream << "runsc port-forward: " << err << "\n";
    return 1;
  }

  if (!config.unix_path.empty()) {
    auto sock =
        platform::DialUnix(config.unix_path, std::chrono::milliseconds(10000), cancel, &err);
    if (!sock) {
      *stderr_stream << "runsc port-forward: " << err << "\n";
      return 1;
    }
    return RelaySocket(cancel, device.serial(), start, std::move(sock), stderr_stream, nullptr);
  }

  uint16_t bound_port = 0;
  std::string bound_addr;
  auto listener =
      platform::ListenTcp("127.0.0.1", config.local_port, &bound_port, &bound_addr, &err);
  if (!listener) {
    *stderr_stream << "runsc port-forward: " << err << "\n";
    return 1;
  }

  const auto& pf = start.port_forward();
  *stdout_stream << "转发 " << bound_addr << " 到容器 \"" << pf.container_id()
                 << "\" 的 127.0.0.1:" << pf.port() << "\n";
  stdout_stream->flush();
  if (!stdout_stream->good()) {
    *stderr_stream << "runsc port-forward: stdout write failed\n";
    return 1;
  }

  auto lifetime = cancel ? cancel->CreateChild() : platform::CancelToken::Create();
  std::mutex stderr_mu;
  int wait_code = 0;

  std::thread wait_thread([lifetime, dev_serial = device.serial(), cid = pf.container_id(),
                           stderr_stream, &stderr_mu, &wait_code]() {
    rosetta::runsc::Start wait_start;
    wait_start.mutable_wait()->set_container_id(cid);
    EdgeSession wait_session;
    wait_session.set_start(std::move(wait_start));
    wait_session.set_stdin_reader([](void*, size_t, std::string*) -> ssize_t { return 0; });
    wait_session.set_stdout_writer([](const void*, size_t, std::string*) { return true; });
    wait_session.set_stderr_writer(
        [stderr_stream, &stderr_mu](const void* buf, size_t len, std::string*) {
          std::lock_guard<std::mutex> lk(stderr_mu);
          stderr_stream->write(static_cast<const char*>(buf), static_cast<std::streamsize>(len));
          stderr_stream->flush();
          return true;
        });
    wait_code = wait_session.Run(lifetime, dev_serial);
    lifetime->Cancel();
  });

  std::vector<std::thread> clients;
  std::string accept_err;
  bool accept_failed = false;
  while (!lifetime->IsCancelled()) {
    bool cancelled = false;
    auto sock = platform::AcceptSocket(listener.get(), lifetime, &cancelled, &accept_err);
    if (!sock) {
      if (!cancelled && !lifetime->IsCancelled()) {
        accept_failed = true;
      }
      break;
    }
    auto shared_fd = std::make_shared<platform::UniqueFd>(std::move(sock));
    clients.emplace_back([lifetime, dev_serial = device.serial(), start, shared_fd, stderr_stream,
                          &stderr_mu]() {
      RelaySocket(lifetime, dev_serial, start, std::move(*shared_fd), stderr_stream, &stderr_mu);
    });
  }

  lifetime->Cancel();
  listener.Reset();
  for (auto& t : clients) {
    if (t.joinable()) {
      t.join();
    }
  }
  if (wait_thread.joinable()) {
    wait_thread.join();
  }

  if (cancel && cancel->IsCancelled()) {
    return 0;
  }
  if (accept_failed) {
    *stderr_stream << "runsc port-forward: " << accept_err << "\n";
    return 1;
  }
  return wait_code;
}

}  // namespace rose::runsc
