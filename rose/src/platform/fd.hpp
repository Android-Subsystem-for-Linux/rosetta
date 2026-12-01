#pragma once

#include <unistd.h>

#include <utility>

namespace rose::platform {

// RAII wrapper for a POSIX file descriptor.
class UniqueFd {
 public:
  UniqueFd() = default;
  explicit UniqueFd(int fd) : fd_(fd) {}
  ~UniqueFd() {
    Reset();
  }

  UniqueFd(const UniqueFd&) = delete;
  UniqueFd& operator=(const UniqueFd&) = delete;

  UniqueFd(UniqueFd&& other) noexcept : fd_(std::exchange(other.fd_, -1)) {}
  UniqueFd& operator=(UniqueFd&& other) noexcept {
    if (this != &other) {
      Reset(std::exchange(other.fd_, -1));
    }
    return *this;
  }

  int get() const {
    return fd_;
  }
  bool valid() const {
    return fd_ >= 0;
  }
  explicit operator bool() const {
    return valid();
  }

  int Release() {
    return std::exchange(fd_, -1);
  }

  void Reset(int new_fd = -1) {
    if (fd_ >= 0) {
      ::close(fd_);
    }
    fd_ = new_fd;
  }

 private:
  int fd_ = -1;
};

}  // namespace rose::platform
