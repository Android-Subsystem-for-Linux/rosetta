#include "rose_app.hpp"

#include <cstdlib>
#include <string>
#include <vector>

#include "docker/docker_cmd.hpp"
#include "runsc/runsc_cmd.hpp"

namespace rose {

namespace {

constexpr const char* kRootUsage =
    "rose [--device <序列号>] <命令> [选项] [参数]\n"
    "\n"
    "命令:\n"
    "  runsc   在设备上运行容器\n"
    "  docker  把设备的 Docker Engine 转发到本机\n"
    "\n"
    "全局选项必须放在命令前。--device 缺省取 ANDROID_SERIAL，都没有时由 adb 选择唯一设备。\n"
    "使用 rose <命令> --help 查看命令帮助。";

}  // namespace

cli::ParseStatus RootCommand::Parse(const std::vector<std::string>& raw_args,
                                    std::ostream* help_out, std::string* error) {
  cli::FlagSet flags("rose");
  flags.AddFunc("device", "adb 设备`序列号`；优先于 ANDROID_SERIAL，缺省由 adb 选择",
                [this](const std::string& value) -> std::string {
                  if (value.empty()) {
                    return "设备序列号不能为空";
                  }
                  device = value;
                  return "";
                });

  std::vector<std::string> rest;
  auto status = flags.Parse(raw_args, kRootUsage, help_out, &rest, error);
  if (status != cli::ParseStatus::kOk) {
    return status;
  }
  if (rest.empty()) {
    if (error != nullptr) {
      *error = "rose: 缺命令；使用 rose --help 查看用法";
    }
    return cli::ParseStatus::kError;
  }
  if (rest[0] != "runsc" && rest[0] != "docker") {
    if (error != nullptr) {
      *error = "rose: 未知命令 \"" + rest[0] + "\"";
    }
    return cli::ParseStatus::kError;
  }
  subcommand = rest[0];
  args.assign(rest.begin() + 1, rest.end());
  return cli::ParseStatus::kOk;
}

int RunRose(const std::vector<std::string>& args, int stdin_fd, std::ostream* stdout_stream,
            std::ostream* stderr_stream) {
  RootCommand cmd;
  if (const char* env_serial = std::getenv("ANDROID_SERIAL"); env_serial != nullptr) {
    cmd.device = env_serial;
  }
  std::string err;
  auto status = cmd.Parse(args, stdout_stream, &err);
  if (status == cli::ParseStatus::kHelp) {
    return 0;
  }
  if (status == cli::ParseStatus::kError) {
    *stderr_stream << err << "\n";
    return 2;
  }
  if (cmd.subcommand == "runsc") {
    return runsc::Run(cmd.args, cmd.device, stdin_fd, stdout_stream, stderr_stream);
  }
  return docker::Run(cmd.args, cmd.device, stdout_stream, stderr_stream);
}

}  // namespace rose
