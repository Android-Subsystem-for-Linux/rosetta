#include "platform/cancel.hpp"

#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <unistd.h>

#include <algorithm>
#include <thread>
#include <utility>

namespace rose::platform {

namespace {

void SetNonBlockingCloexec(int fd) {
  int flags = ::fcntl(fd, F_GETFD, 0);
  if (flags >= 0) {
    ::fcntl(fd, F_SETFD, flags | FD_CLOEXEC);
  }
  int status = ::fcntl(fd, F_GETFL, 0);
  if (status >= 0) {
    ::fcntl(fd, F_SETFL, status | O_NONBLOCK);
  }
}

std::atomic<int> g_signal_write_fd{-1};

void HandleTerminationSignal(int /*signum*/) {
  int fd = g_signal_write_fd.load(std::memory_order_relaxed);
  if (fd >= 0) {
    char byte = 1;
    ssize_t ignored = ::write(fd, &byte, 1);
    (void)ignored;
  }
}

}  // namespace

CancelToken::Registration::Registration(std::weak_ptr<CancelToken> token, uint64_t id)
    : token_(std::move(token)), id_(id) {}

CancelToken::Registration::~Registration() {
  Reset();
}

CancelToken::Registration::Registration(Registration&& other) noexcept
    : token_(std::move(other.token_)), id_(std::exchange(other.id_, 0)) {}

CancelToken::Registration& CancelToken::Registration::operator=(Registration&& other) noexcept {
  if (this != &other) {
    Reset();
    token_ = std::move(other.token_);
    id_ = std::exchange(other.id_, 0);
  }
  return *this;
}

void CancelToken::Registration::Reset() {
  if (id_ != 0) {
    if (auto locked = token_.lock()) {
      locked->Unregister(id_);
    }
    id_ = 0;
  }
}

std::shared_ptr<CancelToken> CancelToken::Create() {
  return std::shared_ptr<CancelToken>(new CancelToken());
}

CancelToken::CancelToken() {
  int fds[2]{-1, -1};
  if (::pipe(fds) == 0) {
    SetNonBlockingCloexec(fds[0]);
    SetNonBlockingCloexec(fds[1]);
    read_fd_ = fds[0];
    write_fd_ = fds[1];
  }
}

CancelToken::~CancelToken() {
  parent_registration_.Reset();
  int wfd = -1;
  {
    std::lock_guard<std::mutex> lock(mutex_);
    wfd = std::exchange(write_fd_, -1);
    callbacks_.clear();
  }
  if (wfd >= 0) {
    ::close(wfd);
  }
  if (read_fd_ >= 0) {
    ::close(read_fd_);
  }
}

void CancelToken::Cancel() {
  std::vector<std::pair<uint64_t, std::function<void()>>> callbacks;
  int wfd = -1;
  {
    std::lock_guard<std::mutex> lock(mutex_);
    if (cancelled_.exchange(true, std::memory_order_acq_rel)) {
      return;
    }
    wfd = std::exchange(write_fd_, -1);
    callbacks.swap(callbacks_);
  }
  if (wfd >= 0) {
    ::close(wfd);
  }
  for (auto& [_, cb] : callbacks) {
    if (cb) {
      cb();
    }
  }
}

CancelToken::Registration CancelToken::OnCancel(std::function<void()> callback) {
  bool run_now = false;
  uint64_t id = 0;
  {
    std::lock_guard<std::mutex> lock(mutex_);
    if (cancelled_.load(std::memory_order_acquire)) {
      run_now = true;
    } else {
      id = next_id_++;
      callbacks_.emplace_back(id, std::move(callback));
    }
  }
  if (run_now) {
    if (callback) {
      callback();
    }
    return Registration();
  }
  return Registration(weak_from_this(), id);
}

void CancelToken::Unregister(uint64_t id) {
  std::lock_guard<std::mutex> lock(mutex_);
  auto it = std::remove_if(callbacks_.begin(), callbacks_.end(),
                           [id](const auto& entry) { return entry.first == id; });
  callbacks_.erase(it, callbacks_.end());
}

std::shared_ptr<CancelToken> CancelToken::CreateChild() {
  auto child = Create();
  std::weak_ptr<CancelToken> weak_child = child;
  child->parent_registration_ = OnCancel([weak_child]() {
    if (auto locked = weak_child.lock()) {
      locked->Cancel();
    }
  });
  return child;
}

bool CancelToken::WaitFor(std::chrono::milliseconds timeout) const {
  if (IsCancelled()) {
    return true;
  }
  if (read_fd_ < 0) {
    return IsCancelled();
  }
  auto deadline = std::chrono::steady_clock::now() + timeout;
  while (!IsCancelled()) {
    auto remaining = std::chrono::duration_cast<std::chrono::milliseconds>(
        deadline - std::chrono::steady_clock::now());
    if (remaining.count() <= 0) {
      return IsCancelled();
    }
    struct pollfd pfd{};
    pfd.fd = read_fd_;
    pfd.events = POLLIN;
    int rc = ::poll(&pfd, 1, static_cast<int>(std::min<int64_t>(remaining.count(), 60000)));
    if (rc > 0) {
      return true;
    }
    if (rc < 0 && errno != EINTR) {
      return IsCancelled();
    }
  }
  return true;
}

SignalScope::SignalScope() : token_(CancelToken::Create()) {
  ::signal(SIGPIPE, SIG_IGN);
  int sig_pipe[2]{-1, -1};
  if (::pipe(sig_pipe) != 0 || ::pipe(stop_pipe_) != 0) {
    if (sig_pipe[0] >= 0) {
      ::close(sig_pipe[0]);
      ::close(sig_pipe[1]);
    }
    return;
  }
  SetNonBlockingCloexec(sig_pipe[0]);
  SetNonBlockingCloexec(sig_pipe[1]);
  SetNonBlockingCloexec(stop_pipe_[0]);
  SetNonBlockingCloexec(stop_pipe_[1]);

  g_signal_write_fd.store(sig_pipe[1], std::memory_order_release);
  struct sigaction sa{};
  sa.sa_handler = HandleTerminationSignal;
  sigemptyset(&sa.sa_mask);
  ::sigaction(SIGINT, &sa, nullptr);
  ::sigaction(SIGTERM, &sa, nullptr);

  int sig_read = sig_pipe[0];
  int sig_write = sig_pipe[1];
  int stop_read = stop_pipe_[0];
  auto tok = token_;

  auto thread = std::make_shared<std::thread>([sig_read, sig_write, stop_read, tok]() {
    struct pollfd pfds[2]{};
    pfds[0].fd = sig_read;
    pfds[0].events = POLLIN;
    pfds[1].fd = stop_read;
    pfds[1].events = POLLIN;
    while (true) {
      int rc = ::poll(pfds, 2, -1);
      if (rc < 0) {
        if (errno == EINTR) {
          continue;
        }
        break;
      }
      if (pfds[0].revents & (POLLIN | POLLHUP)) {
        tok->Cancel();
        break;
      }
      if (pfds[1].revents & (POLLIN | POLLHUP)) {
        break;
      }
    }
    g_signal_write_fd.store(-1, std::memory_order_release);
    ::close(sig_read);
    ::close(sig_write);
  });
  watcher_ = std::move(thread);
}

SignalScope::~SignalScope() {
  ::signal(SIGINT, SIG_DFL);
  ::signal(SIGTERM, SIG_DFL);
  if (stop_pipe_[1] >= 0) {
    ::close(stop_pipe_[1]);
    stop_pipe_[1] = -1;
  }
  if (auto thread = std::static_pointer_cast<std::thread>(watcher_)) {
    if (thread->joinable()) {
      thread->join();
    }
  }
  if (stop_pipe_[0] >= 0) {
    ::close(stop_pipe_[0]);
    stop_pipe_[0] = -1;
  }
}

}  // namespace rose::platform
