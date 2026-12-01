#pragma once

#include <chrono>
#include <cstddef>
#include <cstdint>
#include <memory>
#include <string>
#include <string_view>

#include "platform/cancel.hpp"
#include "platform/fd.hpp"

namespace rose::platform {

bool SetNonBlocking(int fd, bool non_blocking, std::string* error = nullptr);
bool SetCloexec(int fd);

// Splits "host:port" or "[ipv6]:port" (Go net.SplitHostPort semantics).
bool SplitHostPort(std::string_view address, std::string* host, std::string* port,
                   std::string* error);

// Returns true if host is a literal IPv4 (127.0.0.0/8) or IPv6 (::1) loopback IP.
bool IsLoopbackIp(std::string_view host);

// Formats host and port as "host:port" or "[ipv6]:port".
std::string JoinHostPort(std::string_view host, uint16_t port);

// Listens on a literal IPv4 or IPv6 address (port 0 chooses an ephemeral port).
UniqueFd ListenTcp(std::string_view host, uint16_t port, uint16_t* bound_port,
                   std::string* bound_addr, std::string* error);

// Connects to a literal IPv4/IPv6 TCP endpoint with timeout and cancellation.
UniqueFd DialTcp(std::string_view host, uint16_t port, std::chrono::milliseconds timeout,
                 const std::shared_ptr<CancelToken>& cancel, std::string* error);

// Listens on a POSIX AF_UNIX stream socket; removes a stale socket file if present.
UniqueFd ListenUnix(const std::string& path, std::string* error);

// Connects to a POSIX AF_UNIX stream socket.
UniqueFd DialUnix(const std::string& path, std::chrono::milliseconds timeout,
                  const std::shared_ptr<CancelToken>& cancel, std::string* error);

// Accepts one connection from listen_fd, returning invalid fd on cancellation or error.
UniqueFd AcceptSocket(int listen_fd, const std::shared_ptr<CancelToken>& cancel, bool* cancelled,
                      std::string* error);

bool ShutdownWrite(int fd, std::string* error = nullptr);

// Reads up to cap bytes from fd, waking on cancel.
// Returns >0 bytes read, 0 on EOF, -1 on error or cancellation.
ssize_t ReadCancelable(int fd, void* buf, size_t cap, const std::shared_ptr<CancelToken>& cancel,
                       bool* cancelled, std::string* error);

// Writes all len bytes to fd, waking on cancel.
bool WriteAllCancelable(int fd, const void* buf, size_t len,
                        const std::shared_ptr<CancelToken>& cancel, std::string* error);

// Writes all len bytes to a blocking fd (e.g. stdout/stderr).
bool WriteAllBlocking(int fd, const void* buf, size_t len, std::string* error);

}  // namespace rose::platform
