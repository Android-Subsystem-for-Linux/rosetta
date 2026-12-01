#include "platform/process.hpp"

#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <spawn.h>
#include <sys/wait.h>
#include <unistd.h>

#include <algorithm>
#include <cstring>

#include "platform/fd.hpp"
#include "platform/net.hpp"

extern char** environ;

namespace rose::platform {

namespace {

bool MakePipe(UniqueFd* read_end, UniqueFd* write_end, std::string* error) {
  int fds[2]{-1, -1};
  if (::pipe(fds) != 0) {
    if (error != nullptr) {
      *error = std::string("pipe: ") + std::strerror(errno);
    }
    return false;
  }
  read_end->Reset(fds[0]);
  write_end->Reset(fds[1]);
  SetCloexec(read_end->get());
  SetCloexec(write_end->get());
  return true;
}

void DrainPipe(int fd, std::string* out, bool* eof) {
  char buf[4096];
  while (true) {
    ssize_t n = ::read(fd, buf, sizeof(buf));
    if (n > 0) {
      out->append(buf, static_cast<size_t>(n));
      continue;
    }
    if (n == 0) {
      *eof = true;
      return;
    }
    if (errno == EINTR) {
      continue;
    }
    if (errno == EAGAIN || errno == EWOULDBLOCK) {
      return;
    }
    *eof = true;
    return;
  }
}

void ReapChild(pid_t pid, ProcessResult* result) {
  int status = 0;
  while (true) {
    pid_t r = ::waitpid(pid, &status, 0);
    if (r < 0) {
      if (errno == EINTR) {
        continue;
      }
      return;
    }
    if (WIFEXITED(status)) {
      result->exited = true;
      result->exit_code = WEXITSTATUS(status);
    } else if (WIFSIGNALED(status)) {
      result->exited = false;
      result->exit_code = 128 + WTERMSIG(status);
    }
    return;
  }
}

}  // namespace

ProcessResult RunProcess(const std::vector<std::string>& argv, std::chrono::milliseconds timeout,
                         const std::shared_ptr<CancelToken>& cancel, bool merge_stderr) {
  ProcessResult result;
  if (argv.empty()) {
    result.spawn_error = "empty argv";
    return result;
  }
  if (cancel && cancel->IsCancelled()) {
    result.cancelled = true;
    result.spawn_error = "context canceled";
    return result;
  }

  UniqueFd out_r;
  UniqueFd out_w;
  UniqueFd err_r;
  UniqueFd err_w;
  if (!MakePipe(&out_r, &out_w, &result.spawn_error)) {
    return result;
  }
  if (!merge_stderr && !MakePipe(&err_r, &err_w, &result.spawn_error)) {
    return result;
  }

  UniqueFd devnull(::open("/dev/null", O_RDONLY));
  if (devnull) {
    SetCloexec(devnull.get());
  }

  posix_spawn_file_actions_t actions{};
  if (::posix_spawn_file_actions_init(&actions) != 0) {
    result.spawn_error = "posix_spawn_file_actions_init failed";
    return result;
  }
  if (devnull) {
    ::posix_spawn_file_actions_adddup2(&actions, devnull.get(), STDIN_FILENO);
  }
  ::posix_spawn_file_actions_adddup2(&actions, out_w.get(), STDOUT_FILENO);
  ::posix_spawn_file_actions_adddup2(&actions, merge_stderr ? out_w.get() : err_w.get(),
                                     STDERR_FILENO);

  std::vector<char*> c_argv;
  c_argv.reserve(argv.size() + 1);
  for (const auto& arg : argv) {
    c_argv.push_back(const_cast<char*>(arg.c_str()));
  }
  c_argv.push_back(nullptr);

  pid_t pid = -1;
  int rc = ::posix_spawnp(&pid, c_argv[0], &actions, nullptr, c_argv.data(), environ);
  ::posix_spawn_file_actions_destroy(&actions);

  out_w.Reset();
  err_w.Reset();
  devnull.Reset();

  if (rc != 0) {
    result.spawn_error = std::string("exec ") + argv[0] + ": " + std::strerror(rc);
    return result;
  }

  SetNonBlocking(out_r.get(), true);
  if (err_r) {
    SetNonBlocking(err_r.get(), true);
  }

  const auto deadline = timeout.count() > 0 ? std::chrono::steady_clock::now() + timeout
                                            : std::chrono::steady_clock::time_point::max();

  bool out_eof = false;
  bool err_eof = !err_r.valid();
  while (!out_eof || !err_eof) {
    if (cancel && cancel->IsCancelled()) {
      result.cancelled = true;
      ::kill(pid, SIGKILL);
      break;
    }
    int poll_ms = -1;
    if (deadline != std::chrono::steady_clock::time_point::max()) {
      auto now = std::chrono::steady_clock::now();
      if (now >= deadline) {
        result.timed_out = true;
        ::kill(pid, SIGKILL);
        break;
      }
      auto rem = std::chrono::duration_cast<std::chrono::milliseconds>(deadline - now).count();
      poll_ms = static_cast<int>(std::clamp<int64_t>(rem, 1, 60000));
    }

    struct pollfd pfds[3]{};
    nfds_t nfds = 0;
    int out_idx = -1;
    int err_idx = -1;
    int cancel_idx = -1;
    if (!out_eof) {
      out_idx = static_cast<int>(nfds);
      pfds[nfds++] = {out_r.get(), POLLIN, 0};
    }
    if (!err_eof) {
      err_idx = static_cast<int>(nfds);
      pfds[nfds++] = {err_r.get(), POLLIN, 0};
    }
    if (cancel && cancel->wait_fd() >= 0) {
      cancel_idx = static_cast<int>(nfds);
      pfds[nfds++] = {cancel->wait_fd(), POLLIN, 0};
    }

    int ready = ::poll(pfds, nfds, poll_ms);
    if (ready < 0) {
      if (errno == EINTR) {
        continue;
      }
      ::kill(pid, SIGKILL);
      result.spawn_error = std::string("poll: ") + std::strerror(errno);
      break;
    }
    if (ready == 0) {
      continue;
    }
    if (out_idx >= 0 && (pfds[out_idx].revents & (POLLIN | POLLHUP | POLLERR))) {
      DrainPipe(out_r.get(), &result.stdout_data, &out_eof);
    }
    if (err_idx >= 0 && (pfds[err_idx].revents & (POLLIN | POLLHUP | POLLERR))) {
      DrainPipe(err_r.get(), &result.stderr_data, &err_eof);
    }
    if (cancel_idx >= 0 && (pfds[cancel_idx].revents & (POLLIN | POLLHUP | POLLERR))) {
      result.cancelled = true;
      ::kill(pid, SIGKILL);
      break;
    }
  }

  // Wait for child exit; enforce deadline/cancel if child closed stdio before exiting.
  if (!result.cancelled && !result.timed_out) {
    int status = 0;
    while (true) {
      pid_t r = ::waitpid(pid, &status, WNOHANG);
      if (r == pid) {
        if (WIFEXITED(status)) {
          result.exited = true;
          result.exit_code = WEXITSTATUS(status);
        } else if (WIFSIGNALED(status)) {
          result.exited = false;
          result.exit_code = 128 + WTERMSIG(status);
        }
        return result;
      }
      if (r < 0 && errno != EINTR) {
        return result;
      }
      if (cancel && cancel->IsCancelled()) {
        result.cancelled = true;
        ::kill(pid, SIGKILL);
        break;
      }
      if (deadline != std::chrono::steady_clock::time_point::max() &&
          std::chrono::steady_clock::now() >= deadline) {
        result.timed_out = true;
        ::kill(pid, SIGKILL);
        break;
      }
      if (cancel) {
        cancel->WaitFor(std::chrono::milliseconds(10));
      } else {
        ::usleep(10000);
      }
    }
  }

  ReapChild(pid, &result);
  return result;
}

}  // namespace rose::platform
