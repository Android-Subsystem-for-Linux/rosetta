#include <absl/strings/ascii.h>
#include <absl/strings/str_replace.h>
#include <absl/time/time.h>

#include <cstdlib>
#include <string>
#include <vector>

#include "platform/net.hpp"
#include "runsc/cmd_line.hpp"
#include "runsc/cmd_spec.hpp"
#include "runsc/cmd_statefile.hpp"

namespace rose::runsc {

namespace {

bool ValidateProcessPaths(const std::string& cmd, const std::string& rootfs, const std::string& cwd,
                          const std::vector<std::string>& args, std::string* error) {
  if (rootfs.empty() || rootfs[0] != '/' || cwd.empty() || cwd[0] != '/') {
    if (error != nullptr) {
      *error =
          cmd + ": rootfs 和 cwd 必须是绝对路径，rootfs=\"" + rootfs + "\" cwd=\"" + cwd + "\"";
    }
    return false;
  }
  if (args.empty() || args[0].empty()) {
    if (error != nullptr) {
      *error = cmd + ": 缺少程序名";
    }
    return false;
  }
  return true;
}

bool ParseUint16Strict(const std::string& raw, uint16_t* out) {
  if (raw.empty() || raw[0] == '-' || raw[0] == '+') {
    return false;
  }
  char* end = nullptr;
  unsigned long val = std::strtoul(raw.c_str(), &end, 10);
  if (end == nullptr || *end != '\0' || val > 65535) {
    return false;
  }
  *out = static_cast<uint16_t>(val);
  return true;
}

}  // namespace

cli::ParseStatus CommandLine::ParseSpec(const std::vector<std::string>& args, std::string* error) {
  cli::FlagSet flags("runsc spec");
  std::string bundle = ".";
  std::string rootfs;
  std::string cwd = "/";
  flags.AddString("bundle", &bundle, "Mac 上写入 config.json 的现有`目录`；不覆盖已有文件");
  flags.AddString("rootfs", &rootfs, "Android 上已准备好的 rootfs 绝对`路径`（必填）");
  flags.AddString("cwd", &cwd, "guest 进程的绝对工作`目录`");
  std::vector<std::string> pos;
  auto st = flags.Parse(args,
                        "runsc [全局选项] spec [--bundle <目录>] --rootfs <Android 绝对路径> "
                        "[--cwd <guest 目录>] [-- 程序 参数...]",
                        output_, &pos, error);
  if (st != cli::ParseStatus::kOk)
    return st;
  if (pos.empty()) {
    pos.push_back("sh");
  }
  if (!ValidateProcessPaths(flags.name(), rootfs, cwd, pos, error)) {
    return cli::ParseStatus::kError;
  }
  auto spec = BuildBaseOciSpec(rootfs, cwd, pos);
  local_ = [bundle, spec = std::move(spec)](std::string* err) {
    return WriteSpecFile(bundle, spec, err);
  };
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseDo(const std::vector<std::string>& args,
                                      rosetta::runsc::Start* out_start, std::string* error) {
  cli::FlagSet flags("runsc do");
  std::string root;
  std::string cwd = "/";
  flags.AddString("root", &root, "Android 上已准备好的 rootfs 绝对`路径`（必填）");
  flags.AddString("cwd", &cwd, "guest 进程的绝对工作`目录`");
  std::vector<std::string> pos;
  auto st = flags.Parse(
      args,
      "runsc [全局选项] do --root <Android 绝对路径> [--cwd <guest 目录>] [--] <程序> [参数...]",
      output_, &pos, error);
  if (st != cli::ParseStatus::kOk)
    return st;
  if (!ValidateProcessPaths(flags.name(), root, cwd, pos, error)) {
    return cli::ParseStatus::kError;
  }
  auto spec = BuildBaseOciSpec(root, cwd, pos);
  if (!BuildRunFromSpec("do", std::move(spec), network_, /*detach=*/false, out_start, &retained_id_,
                        error)) {
    return cli::ParseStatus::kError;
  }
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseSandboxExec(const std::vector<std::string>& args,
                                               rosetta::runsc::Start* out_start,
                                               std::string* error) {
  cli::FlagSet flags("runsc sandboxexec");
  std::string rootfs;
  std::string cwd = "/";
  std::string options_path;
  flags.AddString("rootfs", &rootfs, "Android 上已准备好的 rootfs 绝对`路径`（必填）");
  flags.AddString("cwd", &cwd, "guest 进程的绝对工作`目录`");
  flags.AddString("options", &options_path,
                  "Mac 上的 SandboxOptions `文件`，支持 textproto 或二进制 Protobuf");
  std::vector<std::string> pos;
  auto st = flags.Parse(args,
                        "runsc sandboxexec --rootfs <Android 绝对路径> --options <Mac 文件> [--cwd "
                        "<guest 目录>] [--] <程序> [参数...]",
                        output_, &pos, error);
  if (st != cli::ParseStatus::kOk)
    return st;
  if (!ValidateProcessPaths(flags.name(), rootfs, cwd, pos, error)) {
    return cli::ParseStatus::kError;
  }
  if (pos[0][0] != '/') {
    if (error != nullptr) {
      *error = "runsc sandboxexec: 程序须为 guest 绝对路径，收到 \"" + pos[0] + "\"";
    }
    return cli::ParseStatus::kError;
  }
  if (options_path.empty()) {
    if (error != nullptr)
      *error = "runsc sandboxexec: 需要 --options";
    return cli::ParseStatus::kError;
  }
  cloud_gvisor_sandboxexec::SandboxOptions opts;
  if (!ReadSandboxOptionsFile(options_path, &opts, error)) {
    return cli::ParseStatus::kError;
  }
  auto spec = BuildBaseOciSpec(rootfs, cwd, pos);
  std::string apply_err;
  if (!ApplySandboxOptions(&spec, opts, &apply_err)) {
    if (error != nullptr)
      *error = "runsc sandboxexec: " + apply_err;
    return cli::ParseStatus::kError;
  }
  if (!BuildRunFromSpec("sandboxexec", std::move(spec), network_, /*detach=*/true, out_start,
                        &retained_id_, error)) {
    return cli::ParseStatus::kError;
  }
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseStatefile(const std::vector<std::string>& args,
                                             std::string* error) {
  cli::FlagSet flags("runsc statefile");
  bool list = false;
  std::string get_key;
  std::string key;
  flags.AddBool("list", &list, "列出镜像头中的元数据键（默认行为）");
  flags.AddString("get", &get_key, "读取镜像头中的一个元数据`键`");
  flags.AddString("key", &key, "镜像完整性校验`密钥`");
  std::vector<std::string> pos;
  auto st = flags.Parse(args, "runsc statefile [--list | --get <键>] [--key <密钥>] <Mac 镜像文件>",
                        output_, &pos, error);
  if (st != cli::ParseStatus::kOk)
    return st;
  if (pos.size() != 1 || pos[0].empty()) {
    if (error != nullptr)
      *error = "runsc statefile: 需要一个 Mac 镜像文件";
    return cli::ParseStatus::kError;
  }
  if (list && !get_key.empty()) {
    if (error != nullptr)
      *error = "runsc statefile: --list 与 --get 只能指定一项";
    return cli::ParseStatus::kError;
  }
  std::string path = pos[0];
  local_ = [this, path, key, get_key](std::string* err) {
    std::string inspect_err;
    if (!InspectStatefile(path, key, get_key, output_, &inspect_err)) {
      if (err != nullptr) {
        *err = "runsc statefile \"" + path + "\": " + inspect_err;
      }
      return false;
    }
    return true;
  };
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseProfile(const std::vector<std::string>& args,
                                           rosetta::runsc::Start* out_start, std::string* error) {
  cli::FlagSet flags("runsc profile");
  std::vector<std::string> pos;
  auto st = flags.Parse(
      args, "runsc [全局选项] profile <cpu|heap|goroutine|block|mutex|trace> [选项] <容器 ID>",
      output_, &pos, error);
  if (st != cli::ParseStatus::kOk)
    return st;
  if (pos.empty()) {
    if (error != nullptr)
      *error = "runsc profile: 缺少采集类型";
    return cli::ParseStatus::kError;
  }
  const std::string kind_name = pos[0];
  std::vector<std::string> sub(pos.begin() + 1, pos.end());

  rosetta::hosted::ProfileRequest::Kind kind = rosetta::hosted::ProfileRequest::KIND_UNSPECIFIED;
  if (!rosetta::hosted::ProfileRequest::Kind_Parse(absl::AsciiStrToUpper(kind_name), &kind) ||
      kind == rosetta::hosted::ProfileRequest::KIND_UNSPECIFIED) {
    if (error != nullptr)
      *error = "runsc profile: 未知采集类型 \"" + kind_name + "\"";
    return cli::ParseStatus::kError;
  }

  cli::FlagSet sub_flags("runsc profile " + kind_name);
  absl::Duration duration = absl::ZeroDuration();
  bool has_duration_flag = false;
  std::string timing_usage;

  auto parse_dur = [](const std::string& raw, absl::Duration* dst) -> std::string {
    std::string normalized = absl::StrReplaceAll(raw, {{"µs", "us"}, {"μs", "us"}});
    if (!absl::ParseDuration(normalized, dst)) {
      return "invalid duration \"" + raw + "\"";
    }
    return "";
  };

  if (kind == rosetta::hosted::ProfileRequest::HEAP) {
    timing_usage = " [--delay <时长>]";
    sub_flags.AddFunc("delay", "采集前的等待时长",
                      [&](const std::string& v) { return parse_dur(v, &duration); });
  } else if (kind != rosetta::hosted::ProfileRequest::GOROUTINE) {
    has_duration_flag = true;
    duration = absl::Seconds(30);
    timing_usage = " [--duration <时长>]";
    sub_flags.AddFunc("duration", "采集时长，例如 5s",
                      [&](const std::string& v) { return parse_dur(v, &duration); });
  }
  std::string output_file;
  sub_flags.AddString("output", &output_file, "写入 Mac 上的`文件`，默认写 stdout");

  std::vector<std::string> sub_pos;
  st = sub_flags.Parse(sub, sub_flags.name() + timing_usage + " [--output <文件>] <容器 ID>",
                       output_, &sub_pos, error);
  if (st != cli::ParseStatus::kOk)
    return st;

  std::string id;
  if (!RequireContainerId("profile " + kind_name, sub_pos, &id, error)) {
    return cli::ParseStatus::kError;
  }
  if (duration < absl::ZeroDuration() || (duration == absl::ZeroDuration() && has_duration_flag)) {
    if (error != nullptr) {
      *error = "runsc profile " + kind_name + ": 非法时长 " + absl::FormatDuration(duration);
    }
    return cli::ParseStatus::kError;
  }
  stdout_path_ = output_file;
  auto* prof = out_start->mutable_profile();
  prof->set_container_id(id);
  prof->mutable_request()->set_kind(kind);
  prof->mutable_request()->set_duration_nanos(absl::ToInt64Nanoseconds(duration));
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseMetricExport(const std::vector<std::string>& args,
                                                rosetta::runsc::Start* out_start,
                                                std::string* error) {
  cli::FlagSet flags("runsc export-metrics");
  std::string prefix = "runsc_";
  std::string filter;
  flags.AddString("exporter-prefix", &prefix, "Prometheus 指标名前缀");
  flags.AddString("sandbox-metrics-filter", &filter, "按加前缀前的指标名匹配`正则表达式`");
  std::vector<std::string> pos;
  auto st = flags.Parse(args,
                        "runsc export-metrics [--exporter-prefix <前缀>] [--sandbox-metrics-filter "
                        "<正则表达式>] <容器 ID>",
                        output_, &pos, error);
  if (st != cli::ParseStatus::kOk)
    return st;
  std::string id;
  if (!RequireContainerId("export-metrics", pos, &id, error))
    return cli::ParseStatus::kError;
  auto* exp = out_start->mutable_export_metrics();
  exp->set_container_id(id);
  exp->set_prefix(prefix);
  exp->set_filter(filter);
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseMetricServer(const std::vector<std::string>& args,
                                                std::string* error) {
  cli::FlagSet flags("runsc metric-server");
  MetricServerConfig cfg;
  flags.AddString("listen", &cfg.address, "Mac 回环监听`地址`，端口 0 由系统分配");
  flags.AddString("exporter-prefix", &cfg.prefix, "Prometheus 指标名前缀");
  std::vector<std::string> pos;
  auto st = flags.Parse(
      args,
      "runsc [全局选项] metric-server [--listen <Mac 回环地址:端口>] [--exporter-prefix <前缀>]",
      output_, &pos, error);
  if (st != cli::ParseStatus::kOk)
    return st;
  if (!pos.empty()) {
    if (error != nullptr)
      *error = "runsc metric-server: 不接受位置参数";
    return cli::ParseStatus::kError;
  }
  std::string host;
  std::string port_str;
  std::string split_err;
  if (!platform::SplitHostPort(cfg.address, &host, &port_str, &split_err) ||
      !platform::IsLoopbackIp(host)) {
    if (error != nullptr) {
      *error =
          "runsc metric-server: --listen 须为 Mac 回环 IP 和端口，收到 \"" + cfg.address + "\"";
    }
    return cli::ParseStatus::kError;
  }
  uint16_t port_num = 0;
  if (!ParseUint16Strict(port_str, &port_num)) {
    if (error != nullptr)
      *error = "runsc metric-server: 无效的监听端口 \"" + port_str + "\"";
    return cli::ParseStatus::kError;
  }
  if (!IsValidExporterPrefix(cfg.prefix)) {
    if (error != nullptr)
      *error = "runsc metric-server: 无效的指标前缀 \"" + cfg.prefix + "\"";
    return cli::ParseStatus::kError;
  }
  metric_server_ = std::move(cfg);
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParsePortForward(const std::vector<std::string>& args,
                                               rosetta::runsc::Start* out_start,
                                               std::string* error) {
  cli::FlagSet flags("runsc port-forward");
  PortForwardConfig pf;
  flags.AddFunc("stream", "连接 Mac 上已有的 Unix socket `路径`，仅转发这一条连接",
                [&](const std::string& p) -> std::string {
                  if (p.empty()) {
                    return "本机 Unix socket 路径不能为空";
                  }
                  pf.unix_path = p;
                  return "";
                });
  std::vector<std::string> pos;
  auto st = flags.Parse(
      args, "runsc port-forward [--stream <Mac Unix socket>] <容器 ID> [本机端口:]guest 端口",
      output_, &pos, error);
  if (st != cli::ParseStatus::kOk)
    return st;
  if (pos.size() != 2 || pos[0].empty()) {
    if (error != nullptr)
      *error = "runsc port-forward: 需要容器 ID 和端口";
    return cli::ParseStatus::kError;
  }
  size_t colon = pos[1].find(':');
  bool has_local = (colon != std::string::npos);
  if (has_local && !pf.unix_path.empty()) {
    if (error != nullptr)
      *error = "runsc port-forward: --stream 只接受 guest 端口";
    return cli::ParseStatus::kError;
  }
  std::string local_str = has_local ? pos[1].substr(0, colon) : "";
  std::string remote_str = has_local ? pos[1].substr(colon + 1) : pos[1];

  uint16_t guest = 0;
  if (!ParseUint16Strict(remote_str, &guest) || guest == 0) {
    if (error != nullptr)
      *error = "runsc port-forward: 无效的 guest 端口 \"" + remote_str + "\"";
    return cli::ParseStatus::kError;
  }
  pf.local_port = guest;
  if (has_local) {
    uint16_t host = 0;
    if (!ParseUint16Strict(local_str, &host)) {
      if (error != nullptr)
        *error = "runsc port-forward: 无效的本机端口 \"" + local_str + "\"";
      return cli::ParseStatus::kError;
    }
    pf.local_port = host;
  }
  forward_ = std::move(pf);
  auto* req = out_start->mutable_port_forward();
  req->set_container_id(pos[0]);
  req->set_port(guest);
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseCpuFeatures(const std::vector<std::string>& args,
                                               rosetta::runsc::Start* out_start,
                                               std::string* error) {
  cli::FlagSet flags("runsc cpu-features");
  bool bitmask = false;
  flags.AddBool("bitmask", &bitmask, "输出逗号分隔的十六进制 uint32 位图");
  std::vector<std::string> pos;
  auto st = flags.Parse(args, "runsc cpu-features [--bitmask] <容器 ID>", output_, &pos, error);
  if (st != cli::ParseStatus::kOk)
    return st;
  std::string id;
  if (!RequireContainerId("cpu-features", pos, &id, error))
    return cli::ParseStatus::kError;
  auto* req = out_start->mutable_cpu_features();
  req->set_container_id(id);
  req->set_bitmask(bitmask);
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParsePlatforms(const std::vector<std::string>& args,
                                             rosetta::runsc::Start* out_start, std::string* error) {
  cli::FlagSet flags("runsc help platforms");
  std::vector<std::string> pos;
  auto st =
      flags.Parse(args, "runsc [全局选项] help platforms\n列出 Android 运行时支持的 Sentry 平台。",
                  output_, &pos, error);
  if (st != cli::ParseStatus::kOk)
    return st;
  if (!pos.empty()) {
    if (error != nullptr)
      *error = "runsc help platforms: 不接受位置参数";
    return cli::ParseStatus::kError;
  }
  out_start->mutable_list_platforms();
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseSyscalls(const std::vector<std::string>& args,
                                            rosetta::runsc::Start* out_start, std::string* error) {
  cli::FlagSet flags("runsc help syscalls");
  std::string os_name = "all";
  std::string arch = "all";
  std::string format = "table";
  std::string filename;
  flags.AddString("os", &os_name, "筛选操作系统，例如 linux");
  flags.AddString("arch", &arch, "筛选架构，例如 arm64");
  flags.AddString("format", &format, "输出格式：table、csv 或 json");
  flags.AddString("filename", &filename, "写入 Mac 上的`文件`，默认写 stdout");
  std::vector<std::string> pos;
  auto st = flags.Parse(args,
                        "runsc help syscalls [--format table|csv|json] [--os <系统>] [--arch "
                        "<架构>] [--filename <Mac 文件>] <容器 ID>",
                        output_, &pos, error);
  if (st != cli::ParseStatus::kOk)
    return st;
  std::string id;
  if (!RequireContainerId("help syscalls", pos, &id, error))
    return cli::ParseStatus::kError;
  rosetta::runsc::SyscallsRequest::Format fmt = rosetta::runsc::SyscallsRequest::FORMAT_UNSPECIFIED;
  if (!rosetta::runsc::SyscallsRequest::Format_Parse(absl::AsciiStrToUpper(format), &fmt) ||
      fmt == rosetta::runsc::SyscallsRequest::FORMAT_UNSPECIFIED) {
    if (error != nullptr)
      *error = "runsc help syscalls: 不支持的格式 \"" + format + "\"";
    return cli::ParseStatus::kError;
  }
  stdout_path_ = filename;
  auto* req = out_start->mutable_syscalls();
  req->set_container_id(id);
  req->set_os(os_name);
  req->set_arch(arch);
  req->set_format(fmt);
  return cli::ParseStatus::kOk;
}

}  // namespace rose::runsc
