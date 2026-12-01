#include "runsc/cmd_trace.hpp"

#include <google/protobuf/json/json.h>

#include <fstream>
#include <sstream>
#include <string>
#include <vector>

namespace rose::runsc {

namespace {

bool ReadTraceConfig(const std::string& path, rosetta::hosted::TraceSessionConfig* out,
                     std::string* error) {
  if (path.empty()) {
    if (error != nullptr) {
      *error = "runsc trace create: 需要 --config";
    }
    return false;
  }
  std::ifstream file(path, std::ios::binary);
  if (!file.is_open()) {
    if (error != nullptr) {
      *error = "runsc trace create: open \"" + path + "\" failed";
    }
    return false;
  }
  std::ostringstream ss;
  ss << file.rdbuf();
  auto status = google::protobuf::json::JsonStringToMessage(ss.str(), out);
  if (!status.ok()) {
    if (error != nullptr) {
      *error = "runsc trace create: 解析 \"" + path + "\": " + std::string(status.message());
    }
    return false;
  }
  return true;
}

bool RequireSingleContainerId(const std::string& cmd, const std::vector<std::string>& pos,
                              std::string* id, std::string* error) {
  if (pos.size() != 1 || pos[0].empty()) {
    if (error != nullptr) {
      *error = "runsc " + cmd + ": 需要一个容器 ID";
    }
    return false;
  }
  *id = pos[0];
  return true;
}

}  // namespace

cli::ParseStatus ParseTraceCommand(const std::vector<std::string>& args, std::ostream* help_out,
                                   rosetta::runsc::Start* out_start, std::string* error) {
  constexpr const char* kUsage =
      "runsc [全局选项] trace <create|delete|list|metadata|stream> [选项] <容器 ID>";
  if (args.empty()) {
    if (error != nullptr) {
      *error = "runsc trace: 缺子命令，使用 runsc trace --help";
    }
    return cli::ParseStatus::kError;
  }
  const std::string& op = args[0];
  std::vector<std::string> sub(args.begin() + 1, args.end());
  if (op == "--help" || op == "-h" || op == "-help") {
    cli::FlagSet flags("runsc trace");
    std::vector<std::string> ignored;
    return flags.Parse({op}, kUsage, help_out, &ignored, error);
  }

  cli::FlagSet flags("runsc trace " + op);
  auto* trace = out_start->mutable_trace();

  if (op == "create") {
    std::string config_path;
    bool force = false;
    flags.AddString("config", &config_path, "Mac 上的 trace 会话 JSON `文件`");
    flags.AddBool("force", &force, "替换同名 trace 会话");
    std::vector<std::string> pos;
    auto st =
        flags.Parse(sub, "runsc [全局选项] trace create --config <Mac 文件> [--force] <容器 ID>",
                    help_out, &pos, error);
    if (st != cli::ParseStatus::kOk) {
      return st;
    }
    std::string id;
    if (!RequireSingleContainerId("trace create", pos, &id, error)) {
      return cli::ParseStatus::kError;
    }
    rosetta::hosted::TraceSessionConfig session;
    if (!ReadTraceConfig(config_path, &session, error)) {
      return cli::ParseStatus::kError;
    }
    trace->set_container_id(id);
    *trace->mutable_create()->mutable_session() = std::move(session);
    trace->mutable_create()->set_force(force);
    return cli::ParseStatus::kOk;
  }

  if (op == "delete") {
    std::string name;
    flags.AddString("name", &name, "要删除的 trace 会话`名称`");
    std::vector<std::string> pos;
    auto st = flags.Parse(sub, "runsc [全局选项] trace delete --name <名称> <容器 ID>", help_out,
                          &pos, error);
    if (st != cli::ParseStatus::kOk) {
      return st;
    }
    std::string id;
    if (!RequireSingleContainerId("trace delete", pos, &id, error)) {
      return cli::ParseStatus::kError;
    }
    if (name.empty()) {
      if (error != nullptr) {
        *error = "runsc trace delete: 需要 --name";
      }
      return cli::ParseStatus::kError;
    }
    trace->set_container_id(id);
    trace->set_delete_name(name);
    return cli::ParseStatus::kOk;
  }

  if (op == "list" || op == "metadata" || op == "stream") {
    std::vector<std::string> pos;
    auto st =
        flags.Parse(sub, "runsc [全局选项] trace " + op + " <容器 ID>", help_out, &pos, error);
    if (st != cli::ParseStatus::kOk) {
      return st;
    }
    std::string id;
    if (!RequireSingleContainerId("trace " + op, pos, &id, error)) {
      return cli::ParseStatus::kError;
    }
    trace->set_container_id(id);
    if (op == "list") {
      trace->mutable_list();
    } else if (op == "metadata") {
      trace->mutable_metadata();
    } else {
      trace->mutable_stream();
    }
    return cli::ParseStatus::kOk;
  }

  if (error != nullptr) {
    *error = "runsc trace: 未知子命令 \"" + op + "\"";
  }
  return cli::ParseStatus::kError;
}

}  // namespace rose::runsc
