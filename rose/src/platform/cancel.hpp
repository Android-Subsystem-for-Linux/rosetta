#pragma once

#include <atomic>
#include <chrono>
#include <cstdint>
#include <functional>
#include <memory>
#include <mutex>
#include <vector>

namespace rose::platform {

// Thread-safe cancellation token with a poll()-able wakeup fd.
// Cancelling closes the internal pipe write-end so every poll() waiter on
// wait_fd() wakes up immediately and permanently.
class CancelToken : public std::enable_shared_from_this<CancelToken> {
 public:
  class Registration {
   public:
    Registration() = default;
    Registration(std::weak_ptr<CancelToken> token, uint64_t id);
    ~Registration();

    Registration(const Registration&) = delete;
    Registration& operator=(const Registration&) = delete;
    Registration(Registration&& other) noexcept;
    Registration& operator=(Registration&& other) noexcept;

    void Reset();

   private:
    std::weak_ptr<CancelToken> token_;
    uint64_t id_ = 0;
  };

  static std::shared_ptr<CancelToken> Create();
  ~CancelToken();

  CancelToken(const CancelToken&) = delete;
  CancelToken& operator=(const CancelToken&) = delete;

  void Cancel();
  bool IsCancelled() const {
    return cancelled_.load(std::memory_order_acquire);
  }
  int wait_fd() const {
    return read_fd_;
  }

  Registration OnCancel(std::function<void()> callback);
  std::shared_ptr<CancelToken> CreateChild();

  // Sleeps until cancelled or timeout elapses. Returns true if cancelled.
  bool WaitFor(std::chrono::milliseconds timeout) const;

 private:
  CancelToken();
  void Unregister(uint64_t id);

  int read_fd_ = -1;
  int write_fd_ = -1;
  std::atomic<bool> cancelled_{false};
  std::mutex mutex_;
  uint64_t next_id_ = 1;
  std::vector<std::pair<uint64_t, std::function<void()>>> callbacks_;
  Registration parent_registration_;
};

// Installs SIGINT/SIGTERM handling (and ignores SIGPIPE) for the process and
// cancels the returned root token when interrupted.
class SignalScope {
 public:
  SignalScope();
  ~SignalScope();

  SignalScope(const SignalScope&) = delete;
  SignalScope& operator=(const SignalScope&) = delete;

  std::shared_ptr<CancelToken> token() const {
    return token_;
  }

 private:
  std::shared_ptr<CancelToken> token_;
  int stop_pipe_[2]{-1, -1};
  std::shared_ptr<void> watcher_;
};

}  // namespace rose::platform
