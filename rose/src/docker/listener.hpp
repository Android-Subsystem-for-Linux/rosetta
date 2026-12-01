#pragma once

#include <sys/types.h>

#include <cstddef>
#include <memory>
#include <string>

#include "platform/cancel.hpp"

namespace rose::docker {

// Abstract local Docker API client connection (AF_UNIX socket or Windows Named Pipe).
class LocalConn {
 public:
  virtual ~LocalConn() = default;

  virtual ssize_t Read(void* buf, size_t cap, const std::shared_ptr<platform::CancelToken>& cancel,
                       bool* cancelled, std::string* error) = 0;
  virtual bool WriteAll(const void* buf, size_t len,
                        const std::shared_ptr<platform::CancelToken>& cancel,
                        std::string* error) = 0;
  virtual void Close() = 0;
};

// Abstract local Docker API listener returning endpoint URI (`unix://...` or `npipe:///...`).
class LocalListener {
 public:
  virtual ~LocalListener() = default;

  static bool DefaultAddress(std::string* address, std::string* error);
  static std::unique_ptr<LocalListener> Listen(const std::string& address, std::string* endpoint,
                                               std::string* error);

  virtual std::unique_ptr<LocalConn> Accept(const std::shared_ptr<platform::CancelToken>& cancel,
                                            bool* cancelled, std::string* error) = 0;
  virtual void Close() = 0;
};

}  // namespace rose::docker
