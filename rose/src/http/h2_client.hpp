#pragma once

#include <sys/types.h>

#include <cstddef>
#include <cstdint>
#include <memory>
#include <mutex>
#include <string>

#include "platform/cancel.hpp"

namespace rose::http {

// One HTTP/2 CONNECT stream over an h2c connection.
class H2ConnectStream {
 public:
  virtual ~H2ConnectStream() = default;

  virtual int status_code() const = 0;
  virtual ssize_t Read(void* buf, size_t cap, const std::shared_ptr<platform::CancelToken>& cancel,
                       std::string* error) = 0;
  virtual bool WriteAll(const void* buf, size_t len,
                        const std::shared_ptr<platform::CancelToken>& cancel,
                        std::string* error) = 0;
  // Sends HTTP/2 END_STREAM on the request direction without closing responses.
  virtual void CloseWrite() = 0;
  virtual void Close() = 0;
};

// Reuses one multiplexed h2c TCP connection to 127.0.0.1:<port> for concurrent
// CONNECT streams and transparently reconnects if the transport drops.
class H2ConnectPool {
 public:
  explicit H2ConnectPool(uint16_t port);
  ~H2ConnectPool();

  H2ConnectPool(const H2ConnectPool&) = delete;
  H2ConnectPool& operator=(const H2ConnectPool&) = delete;

  // Opens one HTTP/2 CONNECT stream to `authority` and waits for response headers.
  // On non-200 HTTP status, still returns the stream with status_code() != 200 so the
  // caller can read the diagnostic body. Returns nullptr on transport/dial error.
  std::shared_ptr<H2ConnectStream> OpenConnect(const std::string& authority,
                                               const std::shared_ptr<platform::CancelToken>& cancel,
                                               std::string* error);

  void CloseAll();

 private:
  class Connection;

  uint16_t port_ = 0;
  std::mutex mutex_;
  std::shared_ptr<Connection> active_;
};

}  // namespace rose::http
