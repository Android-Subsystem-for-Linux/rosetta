#include "adb/adb.hpp"

#include <absl/strings/escaping.h>
#include <absl/strings/str_join.h>
#include <absl/strings/str_replace.h>
#include <absl/strings/strip.h>

#include <chrono>
#include <cstdlib>
#include <string>
#include <vector>

#include "platform/process.hpp"
#include "platform/random.hpp"
#include "rosetta/runsc/runsc.pb.h"

namespace rose::adb {

namespace {

std::string Trim(std::string_view s) {
  while (!s.empty() &&
         (s.front() == ' ' || s.front() == '\t' || s.front() == '\r' || s.front() == '\n')) {
    s.remove_prefix(1);
  }
  while (!s.empty() &&
         (s.back() == ' ' || s.back() == '\t' || s.back() == '\r' || s.back() == '\n')) {
    s.remove_suffix(1);
  }
  return std::string(s);
}

std::string FormatAdbError(const std::vector<std::string>& args,
                           const platform::ProcessResult& res) {
  std::string reason;
  if (!res.spawn_error.empty()) {
    reason = res.spawn_error;
  } else if (res.cancelled) {
    reason = "context canceled";
  } else if (res.timed_out) {
    reason = "context deadline exceeded";
  } else if (res.exited) {
    reason = "exit status " + std::to_string(res.exit_code);
  } else {
    reason = "signal " + std::to_string(res.exit_code - 128);
  }
  return "adb [" + absl::StrJoin(args, " ") + "]: " + reason + ": " + Trim(res.stdout_data);
}

}  // namespace

bool Device::Run(const std::shared_ptr<platform::CancelToken>& cancel,
                 const std::vector<std::string>& arguments, std::string* output, std::string* error,
                 int timeout_ms) const {
  std::vector<std::string> full_args;
  if (!serial_.empty()) {
    full_args.push_back("-s");
    full_args.push_back(serial_);
  }
  full_args.insert(full_args.end(), arguments.begin(), arguments.end());

  std::vector<std::string> argv;
  argv.reserve(full_args.size() + 1);
  argv.push_back("adb");
  argv.insert(argv.end(), full_args.begin(), full_args.end());

  auto res = platform::RunProcess(argv, std::chrono::milliseconds(timeout_ms), cancel,
                                  /*merge_stderr=*/true);
  if (!res.spawn_error.empty() || res.cancelled || res.timed_out || !res.exited ||
      res.exit_code != 0) {
    if (error != nullptr) {
      *error = FormatAdbError(full_args, res);
    }
    return false;
  }
  if (output != nullptr) {
    *output = std::move(res.stdout_data);
  }
  return true;
}

bool Device::Resolve(const std::shared_ptr<platform::CancelToken>& cancel, std::string* error) {
  std::string out;
  if (!Run(cancel, {"get-serialno"}, &out, error)) {
    return false;
  }
  serial_ = Trim(out);
  if (serial_.empty() || serial_ == "unknown" || serial_.find('\r') != std::string::npos ||
      serial_.find('\n') != std::string::npos) {
    if (error != nullptr) {
      *error = "adb 未选择唯一在线设备: \"" + serial_ + "\"";
    }
    return false;
  }
  return true;
}

bool Device::StartSupervisor(const std::shared_ptr<platform::CancelToken>& cancel,
                             std::string* error) const {
  std::string out;
  if (!Run(cancel,
           {"shell", "am", "start-foreground-service", "-n",
            "com.github.rosetta.app/com.github.rosetta.core.SupervisorService"},
           &out, error)) {
    return false;
  }
  std::string trimmed = Trim(out);
  if (trimmed.rfind("Starting service: Intent", 0) != 0 || out.find("Error") != std::string::npos ||
      out.find("Exception") != std::string::npos) {
    if (error != nullptr) {
      *error = "supervisor 启动被拒绝: " + trimmed;
    }
    return false;
  }
  return true;
}

bool Device::Forward(const std::shared_ptr<platform::CancelToken>& cancel,
                     const std::string& remote, uint16_t* local_port, std::string* error) const {
  std::string out;
  if (!Run(cancel, {"forward", "tcp:0", remote}, &out, error)) {
    return false;
  }
  std::string trimmed = Trim(out);
  char* end = nullptr;
  long port = std::strtol(trimmed.c_str(), &end, 10);
  if (trimmed.empty() || end == nullptr || *end != '\0' || port <= 0 || port > 65535) {
    if (error != nullptr) {
      *error = "adb forward 没有返回端口: \"" + out + "\"";
    }
    return false;
  }
  if (local_port != nullptr) {
    *local_port = static_cast<uint16_t>(port);
  }
  return true;
}

bool Device::RemoveForward(uint16_t local_port, std::string* error) const {
  return Run(nullptr, {"forward", "--remove", "tcp:" + std::to_string(local_port)}, nullptr, error,
             5000);
}

bool ReverseBridge::Open(const std::shared_ptr<platform::CancelToken>& cancel, uint16_t host_port,
                         std::string* error) {
  if (!device_.Resolve(cancel, error)) {
    return false;
  }
  uint16_t port = host_port;
  std::string last_err;
  for (int attempt = 0; attempt < 3; ++attempt) {
    if (device_.Run(cancel,
                    {"reverse", "--no-rebind", "tcp:" + std::to_string(port),
                     "tcp:" + std::to_string(host_port)},
                    nullptr, &last_err)) {
      device_port_ = port;
      return true;
    }
    if (last_err.find("cannot rebind") == std::string::npos &&
        last_err.find("cannot bind listener") == std::string::npos) {
      if (error != nullptr) {
        *error = last_err;
      }
      return false;
    }
    auto candidate = platform::RandomEphemeralPort(&last_err);
    if (!candidate.has_value()) {
      if (error != nullptr) {
        *error = last_err;
      }
      return false;
    }
    port = *candidate;
  }
  if (error != nullptr) {
    *error = last_err;
  }
  return false;
}

bool ReverseBridge::Attach(const std::shared_ptr<platform::CancelToken>& cancel,
                           const std::string& token, std::string* error) const {
  const std::string uri =
      "content://com.github.rosetta.app.rose/attach/" + std::to_string(device_port_) + "/" + token;
  std::vector<std::string> argv{"adb"};
  if (!device_.serial().empty()) {
    argv.push_back("-s");
    argv.push_back(device_.serial());
  }
  argv.push_back("shell");
  argv.push_back("-T");
  argv.push_back("content");
  argv.push_back("read");
  argv.push_back("--uri");
  argv.push_back("'" + uri + "'");

  auto res = platform::RunProcess(argv, std::chrono::milliseconds(10000), cancel,
                                  /*merge_stderr=*/false);
  std::string diag = Trim(absl::StrReplaceAll(res.stderr_data, {{token, "<redacted>"}}));
  if (res.cancelled) {
    if (error != nullptr) {
      *error = "设备接入已取消: " + diag;
    }
    return false;
  }
  if (res.timed_out) {
    if (error != nullptr) {
      *error = "设备接入超时: " + diag;
    }
    return false;
  }
  if (res.stdout_data.empty()) {
    std::string run_err = !res.spawn_error.empty()
                              ? res.spawn_error
                              : ("exit status " + std::to_string(res.exit_code));
    if (error != nullptr) {
      *error = "设备接入无回执: " + run_err + ": " + diag;
    }
    return false;
  }

  rosetta::runsc::AttachResult reply;
  if (!reply.ParseFromString(res.stdout_data)) {
    if (error != nullptr) {
      *error = "设备接入回执无法解析: " + absl::BytesToHexString(res.stdout_data) + ": " + diag;
    }
    return false;
  }
  switch (reply.result_case()) {
    case rosetta::runsc::AttachResult::kAccepted:
      return true;
    case rosetta::runsc::AttachResult::kError:
      if (reply.error().empty()) {
        if (error != nullptr) {
          *error = "设备接入拒绝: 空错误文本";
        }
        return false;
      }
      if (error != nullptr) {
        *error = "设备接入拒绝: " + reply.error();
      }
      return false;
    case rosetta::runsc::AttachResult::RESULT_NOT_SET:
    default:
      if (error != nullptr) {
        *error = "设备接入回执缺少结果";
      }
      return false;
  }
}

bool ReverseBridge::Close(std::string* error) const {
  return device_.Run(nullptr, {"reverse", "--remove", "tcp:" + std::to_string(device_port_)},
                     nullptr, error, 5000);
}

}  // namespace rose::adb
