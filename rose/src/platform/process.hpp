#pragma once

#include <chrono>
#include <memory>
#include <string>
#include <vector>

#include "platform/cancel.hpp"

namespace rose::platform {

struct ProcessResult {
  int exit_code = -1;
  bool exited = false;
  bool timed_out = false;
  bool cancelled = false;
  std::string stdout_data;
  std::string stderr_data;
  std::string spawn_error;
};

// Spawns argv[0] via POSIX posix_spawnp (which Cosmopolitan lowers to
// CreateProcessW on Windows, posix_spawn on macOS, and vfork+execve on Linux).
// When merge_stderr is true, stdout and stderr share a single pipe written into
// ProcessResult::stdout_data.
ProcessResult RunProcess(const std::vector<std::string>& argv, std::chrono::milliseconds timeout,
                         const std::shared_ptr<CancelToken>& cancel, bool merge_stderr);

}  // namespace rose::platform
