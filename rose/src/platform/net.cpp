#include "platform/net.hpp"

#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

#include <algorithm>
#include <cstring>
#include <filesystem>

namespace rose::platform {

namespace {

bool WaitSocketConnect(int fd, std::chrono::milliseconds timeout,
                       const std::shared_ptr<CancelToken>& cancel, std::string* error) {
  auto deadline = std::chrono::steady_clock::now() + timeout;
  while (true) {
    if (cancel != nullptr && cancel->IsCancelled()) {
      if (error != nullptr) {
        *error = "context canceled";
      }
      return false;
    }
    auto now = std::chrono::steady_clock::now();
    if (now >= deadline) {
      if (error != nullptr) {
        *error = "connect timeout";
      }
      return false;
    }
    struct pollfd pfds[2]{};
    nfds_t nfds = 1;
    pfds[0].fd = fd;
    pfds[0].events = POLLOUT;
    if (cancel != nullptr && cancel->wait_fd() >= 0) {
      pfds[1].fd = cancel->wait_fd();
      pfds[1].events = POLLIN;
      nfds = 2;
    }
    int wait_ms = static_cast<int>(std::min<int64_t>(
        1000, std::chrono::duration_cast<std::chrono::milliseconds>(deadline - now).count()));
    if (wait_ms < 1) {
      wait_ms = 1;
    }
    int rc = ::poll(pfds, nfds, wait_ms);
    if (rc < 0) {
      if (errno == EINTR) {
        continue;
      }
      if (error != nullptr) {
        *error = std::string("poll: ") + std::strerror(errno);
      }
      return false;
    }
    if (nfds == 2 && (pfds[1].revents & (POLLIN | POLLHUP))) {
      if (error != nullptr) {
        *error = "context canceled";
      }
      return false;
    }
    if (pfds[0].revents & (POLLOUT | POLLERR | POLLHUP)) {
      int sock_err = 0;
      socklen_t sock_len = sizeof(sock_err);
      if (::getsockopt(fd, SOL_SOCKET, SO_ERROR, &sock_err, &sock_len) != 0) {
        if (error != nullptr) {
          *error = std::string("getsockopt: ") + std::strerror(errno);
        }
        return false;
      }
      if (sock_err != 0) {
        if (error != nullptr) {
          *error = std::string("connect: ") + std::strerror(sock_err);
        }
        return false;
      }
      return true;
    }
  }
}

}  // namespace

bool SetNonBlocking(int fd, bool non_blocking, std::string* error) {
  int flags = ::fcntl(fd, F_GETFL, 0);
  if (flags < 0) {
    if (error != nullptr) {
      *error = std::string("fcntl(F_GETFL): ") + std::strerror(errno);
    }
    return false;
  }
  int updated = non_blocking ? (flags | O_NONBLOCK) : (flags & ~O_NONBLOCK);
  if (::fcntl(fd, F_SETFL, updated) != 0) {
    if (error != nullptr) {
      *error = std::string("fcntl(F_SETFL): ") + std::strerror(errno);
    }
    return false;
  }
  return true;
}

bool SetCloexec(int fd) {
  int flags = ::fcntl(fd, F_GETFD, 0);
  if (flags < 0) {
    return false;
  }
  return ::fcntl(fd, F_SETFD, flags | FD_CLOEXEC) == 0;
}

UniqueFd ListenTcp(std::string_view host, uint16_t port, uint16_t* bound_port,
                   std::string* bound_addr, std::string* error) {
  std::string ip(host);
  struct sockaddr_storage storage{};
  socklen_t addr_len = 0;
  int family = AF_UNSPEC;

  struct in_addr v4{};
  struct in6_addr v6{};
  if (::inet_pton(AF_INET, ip.c_str(), &v4) == 1) {
    family = AF_INET;
    auto* sin = reinterpret_cast<struct sockaddr_in*>(&storage);
    sin->sin_family = AF_INET;
    sin->sin_addr = v4;
    sin->sin_port = htons(port);
    addr_len = sizeof(struct sockaddr_in);
  } else if (::inet_pton(AF_INET6, ip.c_str(), &v6) == 1) {
    family = AF_INET6;
    auto* sin6 = reinterpret_cast<struct sockaddr_in6*>(&storage);
    sin6->sin6_family = AF_INET6;
    sin6->sin6_addr = v6;
    sin6->sin6_port = htons(port);
    addr_len = sizeof(struct sockaddr_in6);
  } else {
    if (error != nullptr) {
      *error = "invalid IP address: " + ip;
    }
    return UniqueFd();
  }

  UniqueFd fd(::socket(family, SOCK_STREAM, 0));
  if (!fd) {
    if (error != nullptr) {
      *error = std::string("socket: ") + std::strerror(errno);
    }
    return UniqueFd();
  }
  SetCloexec(fd.get());
  int one = 1;
  ::setsockopt(fd.get(), SOL_SOCKET, SO_REUSEADDR, &one, sizeof(one));
  if (::bind(fd.get(), reinterpret_cast<struct sockaddr*>(&storage), addr_len) != 0) {
    if (error != nullptr) {
      *error = "bind " + JoinHostPort(host, port) + ": " + std::strerror(errno);
    }
    return UniqueFd();
  }
  if (::listen(fd.get(), 128) != 0) {
    if (error != nullptr) {
      *error = std::string("listen: ") + std::strerror(errno);
    }
    return UniqueFd();
  }

  struct sockaddr_storage actual{};
  socklen_t actual_len = sizeof(actual);
  if (::getsockname(fd.get(), reinterpret_cast<struct sockaddr*>(&actual), &actual_len) != 0) {
    if (error != nullptr) {
      *error = std::string("getsockname: ") + std::strerror(errno);
    }
    return UniqueFd();
  }
  char addr_buf[INET6_ADDRSTRLEN]{};
  uint16_t actual_port = 0;
  if (actual.ss_family == AF_INET) {
    const auto* sin = reinterpret_cast<const struct sockaddr_in*>(&actual);
    ::inet_ntop(AF_INET, &sin->sin_addr, addr_buf, sizeof(addr_buf));
    actual_port = ntohs(sin->sin_port);
  } else {
    const auto* sin6 = reinterpret_cast<const struct sockaddr_in6*>(&actual);
    ::inet_ntop(AF_INET6, &sin6->sin6_addr, addr_buf, sizeof(addr_buf));
    actual_port = ntohs(sin6->sin6_port);
  }
  if (bound_port != nullptr) {
    *bound_port = actual_port;
  }
  if (bound_addr != nullptr) {
    *bound_addr = JoinHostPort(addr_buf, actual_port);
  }
  return fd;
}

UniqueFd DialTcp(std::string_view host, uint16_t port, std::chrono::milliseconds timeout,
                 const std::shared_ptr<CancelToken>& cancel, std::string* error) {
  std::string ip(host);
  struct sockaddr_storage storage{};
  socklen_t addr_len = 0;
  int family = AF_UNSPEC;

  struct in_addr v4{};
  struct in6_addr v6{};
  if (::inet_pton(AF_INET, ip.c_str(), &v4) == 1) {
    family = AF_INET;
    auto* sin = reinterpret_cast<struct sockaddr_in*>(&storage);
    sin->sin_family = AF_INET;
    sin->sin_addr = v4;
    sin->sin_port = htons(port);
    addr_len = sizeof(struct sockaddr_in);
  } else if (::inet_pton(AF_INET6, ip.c_str(), &v6) == 1) {
    family = AF_INET6;
    auto* sin6 = reinterpret_cast<struct sockaddr_in6*>(&storage);
    sin6->sin6_family = AF_INET6;
    sin6->sin6_addr = v6;
    sin6->sin6_port = htons(port);
    addr_len = sizeof(struct sockaddr_in6);
  } else {
    if (error != nullptr) {
      *error = "invalid IP address: " + ip;
    }
    return UniqueFd();
  }

  UniqueFd fd(::socket(family, SOCK_STREAM, 0));
  if (!fd) {
    if (error != nullptr) {
      *error = std::string("socket: ") + std::strerror(errno);
    }
    return UniqueFd();
  }
  SetCloexec(fd.get());
  int one = 1;
  ::setsockopt(fd.get(), IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));
  if (!SetNonBlocking(fd.get(), true, error)) {
    return UniqueFd();
  }

  int rc = ::connect(fd.get(), reinterpret_cast<struct sockaddr*>(&storage), addr_len);
  if (rc != 0) {
    if (errno != EINPROGRESS) {
      if (error != nullptr) {
        *error = "connect " + JoinHostPort(host, port) + ": " + std::strerror(errno);
      }
      return UniqueFd();
    }
    if (!WaitSocketConnect(fd.get(), timeout, cancel, error)) {
      return UniqueFd();
    }
  }
  return fd;
}

UniqueFd ListenUnix(const std::string& path, std::string* error) {
  std::filesystem::path p(path);
  std::error_code ec;
  if (p.has_parent_path()) {
    std::filesystem::create_directories(p.parent_path(), ec);
    if (ec) {
      if (error != nullptr) {
        *error = "mkdir " + p.parent_path().string() + ": " + ec.message();
      }
      return UniqueFd();
    }
    ::chmod(p.parent_path().c_str(), 0700);
  }

  struct stat st{};
  if (::lstat(path.c_str(), &st) == 0 && S_ISSOCK(st.st_mode)) {
    if (::unlink(path.c_str()) != 0) {
      if (error != nullptr) {
        *error = "unlink " + path + ": " + std::strerror(errno);
      }
      return UniqueFd();
    }
  }

  struct sockaddr_un addr{};
  if (path.size() >= sizeof(addr.sun_path)) {
    if (error != nullptr) {
      *error = "unix socket path too long: " + path;
    }
    return UniqueFd();
  }
  addr.sun_family = AF_UNIX;
  std::memcpy(addr.sun_path, path.c_str(), path.size() + 1);

  UniqueFd fd(::socket(AF_UNIX, SOCK_STREAM, 0));
  if (!fd) {
    if (error != nullptr) {
      *error = std::string("socket(AF_UNIX): ") + std::strerror(errno);
    }
    return UniqueFd();
  }
  SetCloexec(fd.get());
  if (::bind(fd.get(), reinterpret_cast<struct sockaddr*>(&addr), sizeof(addr)) != 0) {
    if (error != nullptr) {
      *error = "bind " + path + ": " + std::strerror(errno);
    }
    return UniqueFd();
  }
  if (::listen(fd.get(), 128) != 0) {
    if (error != nullptr) {
      *error = std::string("listen: ") + std::strerror(errno);
    }
    return UniqueFd();
  }
  return fd;
}

UniqueFd DialUnix(const std::string& path, std::chrono::milliseconds timeout,
                  const std::shared_ptr<CancelToken>& cancel, std::string* error) {
  struct sockaddr_un addr{};
  if (path.size() >= sizeof(addr.sun_path)) {
    if (error != nullptr) {
      *error = "unix socket path too long: " + path;
    }
    return UniqueFd();
  }
  addr.sun_family = AF_UNIX;
  std::memcpy(addr.sun_path, path.c_str(), path.size() + 1);

  UniqueFd fd(::socket(AF_UNIX, SOCK_STREAM, 0));
  if (!fd) {
    if (error != nullptr) {
      *error = std::string("socket(AF_UNIX): ") + std::strerror(errno);
    }
    return UniqueFd();
  }
  SetCloexec(fd.get());
  if (!SetNonBlocking(fd.get(), true, error)) {
    return UniqueFd();
  }
  int rc = ::connect(fd.get(), reinterpret_cast<struct sockaddr*>(&addr), sizeof(addr));
  if (rc != 0) {
    if (errno != EINPROGRESS) {
      if (error != nullptr) {
        *error = "connect " + path + ": " + std::strerror(errno);
      }
      return UniqueFd();
    }
    if (!WaitSocketConnect(fd.get(), timeout, cancel, error)) {
      return UniqueFd();
    }
  }
  return fd;
}

UniqueFd AcceptSocket(int listen_fd, const std::shared_ptr<CancelToken>& cancel, bool* cancelled,
                      std::string* error) {
  if (cancelled != nullptr) {
    *cancelled = false;
  }
  while (true) {
    if (cancel != nullptr && cancel->IsCancelled()) {
      if (cancelled != nullptr) {
        *cancelled = true;
      }
      return UniqueFd();
    }
    struct pollfd pfds[2]{};
    nfds_t nfds = 1;
    pfds[0].fd = listen_fd;
    pfds[0].events = POLLIN;
    if (cancel != nullptr && cancel->wait_fd() >= 0) {
      pfds[1].fd = cancel->wait_fd();
      pfds[1].events = POLLIN;
      nfds = 2;
    }
    int rc = ::poll(pfds, nfds, 1000);
    if (rc < 0) {
      if (errno == EINTR) {
        continue;
      }
      if (error != nullptr) {
        *error = std::string("poll: ") + std::strerror(errno);
      }
      return UniqueFd();
    }
    if (nfds == 2 && (pfds[1].revents & (POLLIN | POLLHUP))) {
      if (cancelled != nullptr) {
        *cancelled = true;
      }
      return UniqueFd();
    }
    if (pfds[0].revents & (POLLIN | POLLERR | POLLHUP)) {
      int client = ::accept(listen_fd, nullptr, nullptr);
      if (client < 0) {
        if (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK) {
          continue;
        }
        if (error != nullptr) {
          *error = std::string("accept: ") + std::strerror(errno);
        }
        return UniqueFd();
      }
      SetCloexec(client);
      int one = 1;
      ::setsockopt(client, IPPROTO_TCP, TCP_NODELAY, &one, sizeof(one));
      return UniqueFd(client);
    }
  }
}

bool ShutdownWrite(int fd, std::string* error) {
  if (::shutdown(fd, SHUT_WR) != 0) {
    if (errno == ENOTCONN) {
      return true;
    }
    if (error != nullptr) {
      *error = std::string("shutdown(SHUT_WR): ") + std::strerror(errno);
    }
    return false;
  }
  return true;
}

ssize_t ReadCancelable(int fd, void* buf, size_t cap, const std::shared_ptr<CancelToken>& cancel,
                       bool* cancelled, std::string* error) {
  if (cancelled != nullptr) {
    *cancelled = false;
  }
  while (true) {
    if (cancel != nullptr && cancel->IsCancelled()) {
      if (cancelled != nullptr) {
        *cancelled = true;
      }
      return -1;
    }
    struct pollfd pfds[2]{};
    nfds_t nfds = 1;
    pfds[0].fd = fd;
    pfds[0].events = POLLIN;
    if (cancel != nullptr && cancel->wait_fd() >= 0) {
      pfds[1].fd = cancel->wait_fd();
      pfds[1].events = POLLIN;
      nfds = 2;
    }
    int rc = ::poll(pfds, nfds, 1000);
    if (rc < 0) {
      if (errno == EINTR) {
        continue;
      }
      if (error != nullptr) {
        *error = std::string("poll: ") + std::strerror(errno);
      }
      return -1;
    }
    if (nfds == 2 && (pfds[1].revents & (POLLIN | POLLHUP))) {
      if (cancelled != nullptr) {
        *cancelled = true;
      }
      return -1;
    }
    if (pfds[0].revents & (POLLIN | POLLHUP | POLLERR | POLLNVAL)) {
      ssize_t n = ::read(fd, buf, cap);
      if (n < 0) {
        if (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK) {
          continue;
        }
        if (error != nullptr) {
          *error = std::string("read: ") + std::strerror(errno);
        }
        return -1;
      }
      return n;
    }
  }
}

bool WriteAllCancelable(int fd, const void* buf, size_t len,
                        const std::shared_ptr<CancelToken>& cancel, std::string* error) {
  const auto* ptr = static_cast<const uint8_t*>(buf);
  size_t done = 0;
  while (done < len) {
    if (cancel != nullptr && cancel->IsCancelled()) {
      if (error != nullptr) {
        *error = "context canceled";
      }
      return false;
    }
    struct pollfd pfds[2]{};
    nfds_t nfds = 1;
    pfds[0].fd = fd;
    pfds[0].events = POLLOUT;
    if (cancel != nullptr && cancel->wait_fd() >= 0) {
      pfds[1].fd = cancel->wait_fd();
      pfds[1].events = POLLIN;
      nfds = 2;
    }
    int rc = ::poll(pfds, nfds, 1000);
    if (rc < 0) {
      if (errno == EINTR) {
        continue;
      }
      if (error != nullptr) {
        *error = std::string("poll: ") + std::strerror(errno);
      }
      return false;
    }
    if (nfds == 2 && (pfds[1].revents & (POLLIN | POLLHUP))) {
      if (error != nullptr) {
        *error = "context canceled";
      }
      return false;
    }
    if (pfds[0].revents & (POLLOUT | POLLERR | POLLHUP | POLLNVAL)) {
      ssize_t n = ::write(fd, ptr + done, len - done);
      if (n < 0) {
        if (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK) {
          continue;
        }
        if (error != nullptr) {
          *error = std::string("write: ") + std::strerror(errno);
        }
        return false;
      }
      done += static_cast<size_t>(n);
    }
  }
  return true;
}

bool WriteAllBlocking(int fd, const void* buf, size_t len, std::string* error) {
  const auto* ptr = static_cast<const uint8_t*>(buf);
  size_t done = 0;
  while (done < len) {
    ssize_t n = ::write(fd, ptr + done, len - done);
    if (n < 0) {
      if (errno == EINTR) {
        continue;
      }
      if (error != nullptr) {
        *error = std::string("write: ") + std::strerror(errno);
      }
      return false;
    }
    done += static_cast<size_t>(n);
  }
  return true;
}

}  // namespace rose::platform
