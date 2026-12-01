#include "runsc/cmd_line.hpp"

#include <absl/strings/ascii.h>
#include <absl/strings/str_join.h>
#include <re2/re2.h>

#include <climits>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <limits>
#include <sstream>
#include <string>
#include <vector>

#include "rose_version.h"
#include "runsc/cmd_spec.hpp"
#include "runsc/cmd_trace.hpp"

namespace rose::runsc {

namespace {

constexpr const char* kOciSpecVersion = "1.3.0";

constexpr const char* kCommandUsage =
    "runsc [--network sandbox|none] <命令> [选项] [参数]\n"
    "runsc --version\n"
    "\n"
    "命令:\n"
    "  spec [--bundle <目录>] --rootfs <Android 绝对路径> [--cwd <guest 目录>] [-- 程序 参数...]\n"
    "  do --root <Android 绝对路径> [--cwd <guest 目录>] [--] <程序> [参数...]\n"
    "  sandboxexec --rootfs <Android 绝对路径> --options <Mac 文件> [--cwd <guest 目录>] [--] "
    "<程序> [参数...]\n"
    "  run [--bundle <目录>] [--detach] <容器 ID>\n"
    "  create [--bundle <目录>] <容器 ID>\n"
    "  start <容器 ID>\n"
    "  exec [--cwd <guest 目录>] [--env <名称=值>]... <容器 ID> [--] <命令> [参数...]\n"
    "  port-forward [--stream <Mac Unix socket>] <容器 ID> [本机端口:]guest 端口\n"
    "  checkpoint --image-path <Android 目录> [--leave-running] <容器 ID>\n"
    "  restore [--bundle <目录>] --image-path <Android 目录> [--detach] <容器 ID>\n"
    "  statefile [--list | --get <键>] [--key <密钥>] <Mac 镜像文件>\n"
    "  kill [--all] <容器 ID> [信号]\n"
    "  state | delete | pause | resume | wait <容器 ID>\n"
    "  ps [--format table|json] <容器 ID>\n"
    "  usage [--full] <容器 ID>\n"
    "  events [--stats] [--interval <秒>] <容器 ID>\n"
    "  read-control <容器 ID> <控制器> <cgroup 路径> <文件名>\n"
    "  write-control <容器 ID> <控制器> <cgroup 路径> <文件名> <值>\n"
    "  update --pids-limit <上限> <容器 ID>\n"
    "  read [--offset <偏移>] [--size <字节数>] <容器 ID> <guest 绝对路径>\n"
    "  debug [--stacks] [--ps] [--log-level warning|info|debug] <容器 ID>\n"
    "  profile <cpu|heap|goroutine|block|mutex|trace> [选项] <容器 ID>\n"
    "  trace <create|delete|list|metadata|stream> [选项] <容器 ID>\n"
    "  metric-metadata <容器 ID>\n"
    "  export-metrics [--exporter-prefix <前缀>] [--sandbox-metrics-filter <正则表达式>] <容器 "
    "ID>\n"
    "  metric-server [--listen <Mac 回环地址:端口>] [--exporter-prefix <前缀>]\n"
    "  features\n"
    "  cpu-features [--bitmask] <容器 ID>\n"
    "  list [--quiet] [--format text|json]\n"
    "  help platforms\n"
    "  help syscalls [--format table|csv|json] [--os <系统>] [--arch <架构>] [--filename <Mac "
    "文件>] <容器 ID>\n"
    "  help [命令]\n"
    "  flags\n"
    "\n"
    "全局选项必须放在子命令前，子命令选项必须放在容器 ID 前。\n"
    "使用 runsc <命令> --help 查看命令帮助。";

}  // namespace

bool CommandLine::IsValidContainerId(const std::string& id) {
  static const re2::RE2 kPattern(R"(^[\w+\.-]+$)");
  return re2::RE2::FullMatch(id, kPattern);
}

bool CommandLine::ParseLinuxSignal(const std::string& value, int32_t* out_signal,
                                   std::string* error) {
  if (!value.empty()) {
    char* end = nullptr;
    long num = std::strtol(value.c_str(), &end, 10);
    if (end != nullptr && *end == '\0' && num > 0 && num < 65) {
      *out_signal = static_cast<int32_t>(num);
      return true;
    }
  }
  std::string name = absl::AsciiStrToUpper(value);
  if (name.rfind("SIG", 0) != 0) {
    name = "SIG" + name;
  }
  // Guest signals use the Linux generic ABI, not Darwin/BSD host signal numbers.
  static constexpr const char* kLinuxSignals[] = {
      "",          "SIGHUP",  "SIGINT",    "SIGQUIT", "SIGILL",   "SIGTRAP", "SIGABRT", "SIGBUS",
      "SIGFPE",    "SIGKILL", "SIGUSR1",   "SIGSEGV", "SIGUSR2",  "SIGPIPE", "SIGALRM", "SIGTERM",
      "SIGSTKFLT", "SIGCHLD", "SIGCONT",   "SIGSTOP", "SIGTSTP",  "SIGTTIN", "SIGTTOU", "SIGURG",
      "SIGXCPU",   "SIGXFSZ", "SIGVTALRM", "SIGPROF", "SIGWINCH", "SIGIO",   "SIGPWR",  "SIGSYS",
  };
  for (size_t i = 1; i < sizeof(kLinuxSignals) / sizeof(kLinuxSignals[0]); ++i) {
    if (name == kLinuxSignals[i]) {
      *out_signal = static_cast<int32_t>(i);
      return true;
    }
  }
  if (error != nullptr) {
    *error = "runsc kill: 非法信号 \"" + value + "\"";
  }
  return false;
}

cli::ParseStatus CommandLine::Parse(const std::vector<std::string>& args,
                                    rosetta::runsc::Start* out_start, std::string* error) {
  local_ = nullptr;
  stdout_path_.clear();
  retained_id_.clear();
  forward_.reset();
  metric_server_.reset();
  network_.clear();
  if (out_start != nullptr) {
    out_start->Clear();
  }

  cli::FlagSet flags("runsc");
  bool version = false;
  flags.AddBool("version", &version, "显示本机 runsc 的源码版本和 OCI 规范版本");
  flags.AddFunc("network",
                "新容器的网络：sandbox 经 NAT 网关出网，none 只有回环；缺省按 OCI "
                "annotation，没有时为 sandbox",
                [this](const std::string& value) -> std::string {
                  std::string net_err;
                  if (!ParseNetworkMode(value, nullptr, &net_err)) {
                    return net_err;
                  }
                  network_ = value;
                  return "";
                });

  std::vector<std::string> rest;
  auto status = flags.Parse(args, kCommandUsage, output_, &rest, error);
  if (status != cli::ParseStatus::kOk) {
    return status;
  }
  if (version) {
    local_ = [this](std::string* err) {
      *output_ << "runsc version rosetta " << kRoseGitRevision << "\nspec: " << kOciSpecVersion
               << "\n";
      if (!output_->good()) {
        if (err != nullptr) {
          *err = "stdout write failed";
        }
        return false;
      }
      return true;
    };
    return cli::ParseStatus::kOk;
  }
  if (rest.empty()) {
    if (error != nullptr) {
      *error = "runsc: 缺子命令；使用 runsc --help 查看用法";
    }
    return cli::ParseStatus::kError;
  }

  std::string name = rest[0];
  std::vector<std::string> sub(rest.begin() + 1, rest.end());
  if (name == "help") {
    if (!sub.empty() && sub[0] == "platforms") {
      return ParsePlatforms(std::vector<std::string>(sub.begin() + 1, sub.end()), out_start, error);
    }
    if (!sub.empty() && sub[0] == "syscalls") {
      return ParseSyscalls(std::vector<std::string>(sub.begin() + 1, sub.end()), out_start, error);
    }
    if (sub.size() > 1) {
      if (error != nullptr) {
        *error = "runsc help: 至多指定一个命令，收到 [" + absl::StrJoin(sub, " ") + "]";
      }
      return cli::ParseStatus::kError;
    }
    if (sub.empty()) {
      std::vector<std::string> ignored;
      return flags.Parse({"--help"}, kCommandUsage, output_, &ignored, error);
    }
    name = sub[0];
    sub = {"--help"};
  }
  return ParseCommand(name, sub, flags, out_start, error);
}

cli::ParseStatus CommandLine::ParseCommand(const std::string& name,
                                           const std::vector<std::string>& args,
                                           const cli::FlagSet& global_flags,
                                           rosetta::runsc::Start* out_start, std::string* error) {
  if (name == "flags")
    return ParseFlagsCommand(global_flags, args, error);
  if (name == "spec")
    return ParseSpec(args, error);
  if (name == "do")
    return ParseDo(args, out_start, error);
  if (name == "sandboxexec")
    return ParseSandboxExec(args, out_start, error);
  if (name == "statefile")
    return ParseStatefile(args, error);
  if (name == "run")
    return ParseRun(args, out_start, error);
  if (name == "create")
    return ParseCreate(args, out_start, error);
  if (name == "checkpoint")
    return ParseCheckpoint(args, out_start, error);
  if (name == "restore")
    return ParseRestore(args, out_start, error);
  if (name == "exec")
    return ParseExec(args, out_start, error);
  if (name == "port-forward")
    return ParsePortForward(args, out_start, error);
  if (name == "kill")
    return ParseKill(args, out_start, error);
  if (name == "ps")
    return ParsePs(args, out_start, error);
  if (name == "usage")
    return ParseUsage(args, out_start, error);
  if (name == "events")
    return ParseEvents(args, out_start, error);
  if (name == "features")
    return ParseFeatures(args, out_start, error);
  if (name == "cpu-features")
    return ParseCpuFeatures(args, out_start, error);
  if (name == "update")
    return ParseUpdate(args, out_start, error);
  if (name == "read")
    return ParseRead(args, out_start, error);
  if (name == "debug")
    return ParseDebug(args, out_start, error);
  if (name == "profile")
    return ParseProfile(args, out_start, error);
  if (name == "trace")
    return ParseTraceCommand(args, output_, out_start, error);
  if (name == "export-metrics")
    return ParseMetricExport(args, out_start, error);
  if (name == "metric-server")
    return ParseMetricServer(args, error);
  if (name == "read-control" || name == "write-control") {
    return ParseCgroupControl(name, args, out_start, error);
  }
  if (name == "list")
    return ParseList(args, out_start, error);
  if (name == "start" || name == "state" || name == "delete" || name == "pause" ||
      name == "resume" || name == "wait" || name == "metric-metadata") {
    return ParseControl(name, args, out_start, error);
  }
  if (error != nullptr) {
    *error = "runsc: 未知子命令 \"" + name + "\"";
  }
  return cli::ParseStatus::kError;
}

bool CommandLine::RequireContainerId(const std::string& cmd, const std::vector<std::string>& args,
                                     std::string* id, std::string* error) const {
  if (args.size() != 1 || args[0].empty()) {
    if (error != nullptr) {
      *error = "runsc " + cmd + ": 需要一个容器 ID，收到 [" + absl::StrJoin(args, " ") + "]";
    }
    return false;
  }
  *id = args[0];
  return true;
}

bool CommandLine::ReadBundle(const std::string& cmd, const std::string& bundle,
                             const std::vector<std::string>& args,
                             rosetta::runsc::ContainerConfig* out, std::string* error) const {
  std::string id;
  if (!RequireContainerId(cmd, args, &id, error)) {
    return false;
  }
  if (!IsValidContainerId(id)) {
    if (error != nullptr) {
      *error = "runsc " + cmd + ": 容器 ID \"" + id + "\" 只能由字母、数字和 _+.- 组成";
    }
    return false;
  }
  std::error_code ec;
  std::filesystem::path abs_bundle = std::filesystem::absolute(bundle, ec);
  if (ec) {
    if (error != nullptr) {
      *error = "runsc " + cmd + ": 解析 bundle 路径 \"" + bundle + "\": " + ec.message();
    }
    return false;
  }
  abs_bundle = abs_bundle.lexically_normal();
  // Strip trailing slash unless root "/" to match Go filepath.Abs.
  std::string bundle_str = abs_bundle.string();
  while (bundle_str.size() > 1 && bundle_str.back() == '/') {
    bundle_str.pop_back();
  }
  std::string config_path = (std::filesystem::path(bundle_str) / "config.json").string();
  std::ifstream file(config_path, std::ios::binary);
  if (!file.is_open()) {
    if (error != nullptr) {
      *error = "runsc " + cmd + ": 读取配置 \"" + config_path + "\": failed to open";
    }
    return false;
  }
  std::ostringstream ss;
  ss << file.rdbuf();
  std::string spec = ss.str();

  if (!network_.empty()) {
    std::string patched;
    std::string net_err;
    if (!ApplyNetworkToBundleJson(spec, network_, &patched, &net_err)) {
      if (error != nullptr) {
        *error = "runsc " + cmd + ": \"" + config_path + "\": " + net_err;
      }
      return false;
    }
    spec = std::move(patched);
  }
  out->set_container_id(id);
  out->set_spec_json(spec);
  out->set_bundle_path(bundle_str);
  return true;
}

cli::ParseStatus CommandLine::ParseFlagsCommand(const cli::FlagSet& global_flags,
                                                const std::vector<std::string>& args,
                                                std::string* error) {
  cli::FlagSet flags("runsc flags");
  std::vector<std::string> pos;
  auto st = flags.Parse(args, "runsc flags\n列出本机 runsc 的全局选项。", output_, &pos, error);
  if (st != cli::ParseStatus::kOk)
    return st;
  if (!pos.empty()) {
    if (error != nullptr)
      *error = "runsc flags: 不接受位置参数";
    return cli::ParseStatus::kError;
  }
  std::string defaults = global_flags.FormatDefaults();
  local_ = [this, defaults](std::string* err) {
    *output_ << defaults;
    if (!output_->good()) {
      if (err != nullptr)
        *err = "stdout write failed";
      return false;
    }
    return true;
  };
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseRun(const std::vector<std::string>& args,
                                       rosetta::runsc::Start* out_start, std::string* error) {
  cli::FlagSet flags("runsc run");
  std::string bundle = ".";
  bool detach = false;
  flags.AddString("bundle", &bundle, "Mac 上包含 config.json 的 bundle `目录`");
  flags.AddBool("detach", &detach, "启动后立即返回并保留容器；stdin EOF，输出由 Android 丢弃");
  std::vector<std::string> pos;
  auto st = flags.Parse(args, "runsc [全局选项] run [--bundle <目录>] [--detach] <容器 ID>",
                        output_, &pos, error);
  if (st != cli::ParseStatus::kOk)
    return st;
  auto* run = out_start->mutable_run();
  if (!ReadBundle("run", bundle, pos, run->mutable_container(), error)) {
    return cli::ParseStatus::kError;
  }
  run->set_detach(detach);
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseCreate(const std::vector<std::string>& args,
                                          rosetta::runsc::Start* out_start, std::string* error) {
  cli::FlagSet flags("runsc create");
  std::string bundle = ".";
  flags.AddString("bundle", &bundle, "Mac 上包含 config.json 的 bundle `目录`");
  std::vector<std::string> pos;
  auto st = flags.Parse(args, "runsc [全局选项] create [--bundle <目录>] <容器 ID>", output_, &pos,
                        error);
  if (st != cli::ParseStatus::kOk)
    return st;
  if (!ReadBundle("create", bundle, pos, out_start->mutable_create(), error)) {
    return cli::ParseStatus::kError;
  }
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseCheckpoint(const std::vector<std::string>& args,
                                              rosetta::runsc::Start* out_start,
                                              std::string* error) {
  cli::FlagSet flags("runsc checkpoint");
  std::string image_path;
  bool leave_running = false;
  flags.AddString("image-path", &image_path, "Android 上保存 checkpoint 镜像的绝对路径`目录`");
  flags.AddBool("leave-running", &leave_running, "保存后容器继续运行；缺省时容器随后退出");
  std::vector<std::string> pos;
  auto st = flags.Parse(
      args, "runsc [全局选项] checkpoint --image-path <Android 目录> [--leave-running] <容器 ID>",
      output_, &pos, error);
  if (st != cli::ParseStatus::kOk)
    return st;
  std::string id;
  if (!RequireContainerId("checkpoint", pos, &id, error))
    return cli::ParseStatus::kError;
  if (image_path.empty()) {
    if (error != nullptr)
      *error = "runsc checkpoint: 缺 --image-path";
    return cli::ParseStatus::kError;
  }
  auto* cp = out_start->mutable_checkpoint();
  cp->set_container_id(id);
  cp->set_image_path(image_path);
  cp->set_leave_running(leave_running);
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseRestore(const std::vector<std::string>& args,
                                           rosetta::runsc::Start* out_start, std::string* error) {
  cli::FlagSet flags("runsc restore");
  std::string bundle = ".";
  std::string image_path;
  bool detach = false;
  flags.AddString("bundle", &bundle, "Mac 上包含 config.json 的 bundle `目录`");
  flags.AddString("image-path", &image_path, "Android 上保存 checkpoint 镜像的绝对路径`目录`");
  flags.AddBool("detach", &detach, "恢复后立即返回并保留容器；stdin EOF，输出由 Android 丢弃");
  std::vector<std::string> pos;
  auto st = flags.Parse(
      args,
      "runsc [全局选项] restore [--bundle <目录>] --image-path <Android 目录> [--detach] <容器 ID>",
      output_, &pos, error);
  if (st != cli::ParseStatus::kOk)
    return st;
  if (image_path.empty()) {
    if (error != nullptr)
      *error = "runsc restore: 缺 --image-path";
    return cli::ParseStatus::kError;
  }
  auto* restore = out_start->mutable_restore();
  if (!ReadBundle("restore", bundle, pos, restore->mutable_container(), error)) {
    return cli::ParseStatus::kError;
  }
  restore->set_image_path(image_path);
  restore->set_detach(detach);
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseExec(const std::vector<std::string>& args,
                                        rosetta::runsc::Start* out_start, std::string* error) {
  cli::FlagSet flags("runsc exec");
  rosetta::hosted::ExecOverrides overrides;
  flags.AddFunc("cwd", "覆盖 guest 工作目录（绝对路径）",
                [&](const std::string& dir) -> std::string {
                  if (dir.empty() || dir[0] != '/') {
                    return "guest 工作目录 \"" + dir + "\" 不是绝对路径";
                  }
                  overrides.set_cwd(dir);
                  return "";
                });
  flags.AddFunc("env", "添加或覆盖环境变量`名称=值`，可重复指定",
                [&](const std::string& entry) -> std::string {
                  size_t eq = entry.find('=');
                  if (eq == std::string::npos || eq == 0) {
                    return "环境变量应为名称=值";
                  }
                  overrides.add_env(entry);
                  return "";
                });
  std::vector<std::string> pos;
  auto st = flags.Parse(args,
                        "runsc [全局选项] exec [--cwd <guest 目录>] [--env <名称=值>]... <容器 ID> "
                        "[--] <命令> [参数...]",
                        output_, &pos, error);
  if (st != cli::ParseStatus::kOk)
    return st;
  if (pos.empty() || pos[0].empty()) {
    if (error != nullptr)
      *error = "runsc exec: 缺容器 ID";
    return cli::ParseStatus::kError;
  }
  size_t cmd_idx = 1;
  if (cmd_idx < pos.size() && pos[cmd_idx] == "--") {
    ++cmd_idx;
  }
  if (cmd_idx >= pos.size()) {
    if (error != nullptr)
      *error = "runsc exec: 容器 \"" + pos[0] + "\" 缺命令";
    return cli::ParseStatus::kError;
  }
  for (size_t i = cmd_idx; i < pos.size(); ++i) {
    overrides.add_argv(pos[i]);
  }
  auto* exec = out_start->mutable_exec();
  exec->set_container_id(pos[0]);
  *exec->mutable_request()->mutable_overrides() = std::move(overrides);
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseKill(const std::vector<std::string>& args,
                                        rosetta::runsc::Start* out_start, std::string* error) {
  cli::FlagSet flags("runsc kill");
  bool all = false;
  flags.AddBool("all", &all, "向容器内全部进程发送信号");
  std::vector<std::string> pos;
  auto st = flags.Parse(args, "runsc [全局选项] kill [--all] <容器 ID> [信号，默认 TERM]", output_,
                        &pos, error);
  if (st != cli::ParseStatus::kOk)
    return st;
  if (pos.empty() || pos.size() > 2 || pos[0].empty()) {
    if (error != nullptr)
      *error = "runsc kill: 需要容器 ID 和可选信号";
    return cli::ParseStatus::kError;
  }
  int32_t sig = 15;
  if (pos.size() == 2 && !ParseLinuxSignal(pos[1], &sig, error)) {
    return cli::ParseStatus::kError;
  }
  auto* kill = out_start->mutable_kill();
  kill->set_container_id(pos[0]);
  kill->set_all(all);
  kill->set_signal(sig);
  return cli::ParseStatus::kOk;
}

}  // namespace rose::runsc
