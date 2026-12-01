#include <absl/strings/ascii.h>

#include <limits>
#include <optional>
#include <string>
#include <vector>

#include "runsc/cmd_line.hpp"

namespace rose::runsc {

cli::ParseStatus CommandLine::ParsePs(const std::vector<std::string>& args,
                                      rosetta::runsc::Start* out_start, std::string* error) {
  cli::FlagSet flags("runsc ps");
  std::string format = "table";
  flags.AddString("format", &format, "输出格式: table 或 json(PID 数组)");
  std::vector<std::string> pos;
  auto st = flags.Parse(args, "runsc [全局选项] ps [--format table|json] <容器 ID>", output_, &pos,
                        error);
  if (st != cli::ParseStatus::kOk) {
    return st;
  }
  std::string id;
  if (!RequireContainerId("ps", pos, &id, error)) {
    return cli::ParseStatus::kError;
  }
  auto* ps = out_start->mutable_ps();
  ps->set_container_id(id);
  if (format == "table") {
    ps->set_format(rosetta::runsc::Ps::TABLE);
  } else if (format == "json") {
    ps->set_format(rosetta::runsc::Ps::JSON);
  } else {
    if (error != nullptr) {
      *error = "runsc ps: 不支持的格式 \"" + format + "\"";
    }
    return cli::ParseStatus::kError;
  }
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseUsage(const std::vector<std::string>& args,
                                         rosetta::runsc::Start* out_start, std::string* error) {
  cli::FlagSet flags("runsc usage");
  bool full = false;
  flags.AddBool("full", &full, "按类别采集详细的内存用量");
  std::vector<std::string> pos;
  auto st = flags.Parse(args, "runsc [全局选项] usage [--full] <容器 ID>", output_, &pos, error);
  if (st != cli::ParseStatus::kOk) {
    return st;
  }
  std::string id;
  if (!RequireContainerId("usage", pos, &id, error)) {
    return cli::ParseStatus::kError;
  }
  auto* req = out_start->mutable_memory_usage();
  req->set_container_id(id);
  req->set_full(full);
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseEvents(const std::vector<std::string>& args,
                                          rosetta::runsc::Start* out_start, std::string* error) {
  cli::FlagSet flags("runsc events");
  bool stats = false;
  int64_t interval = 5;
  flags.AddBool("stats", &stats, "采集一次统计后退出");
  flags.AddInt64("interval", &interval, "持续输出时的采集间隔，单位秒");
  std::vector<std::string> pos;
  auto st = flags.Parse(args, "runsc [全局选项] events [--stats] [--interval <秒>] <容器 ID>",
                        output_, &pos, error);
  if (st != cli::ParseStatus::kOk) {
    return st;
  }
  std::string id;
  if (!RequireContainerId("events", pos, &id, error)) {
    return cli::ParseStatus::kError;
  }
  if (interval <= 0 || interval > std::numeric_limits<int32_t>::max()) {
    if (error != nullptr) {
      *error = "runsc events: 非法采集间隔 " + std::to_string(interval) + " 秒";
    }
    return cli::ParseStatus::kError;
  }
  auto* ev = out_start->mutable_events();
  ev->set_container_id(id);
  ev->set_stats(stats);
  ev->set_interval_seconds(static_cast<int32_t>(interval));
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseCgroupControl(const std::string& name,
                                                 const std::vector<std::string>& args,
                                                 rosetta::runsc::Start* out_start,
                                                 std::string* error) {
  std::string usage = "runsc [全局选项] " + name + " <容器 ID> <控制器> <cgroup 路径> <文件名>";
  size_t expected = 4;
  if (name == "write-control") {
    usage += " <值>";
    expected = 5;
  }
  cli::FlagSet flags("runsc " + name);
  std::vector<std::string> pos;
  auto st = flags.Parse(args, usage, output_, &pos, error);
  if (st != cli::ParseStatus::kOk) {
    return st;
  }
  if (pos.size() != expected || pos[0].empty()) {
    if (error != nullptr) {
      *error = "runsc " + name + ": 需要 " + std::to_string(expected) + " 个位置参数和非空容器 ID";
    }
    return cli::ParseStatus::kError;
  }
  if (name == "read-control") {
    auto* ref = out_start->mutable_read_control();
    ref->set_container_id(pos[0]);
    ref->set_controller(pos[1]);
    ref->set_path(pos[2]);
    ref->set_name(pos[3]);
  } else {
    auto* wr = out_start->mutable_write_control();
    auto* ref = wr->mutable_file();
    ref->set_container_id(pos[0]);
    ref->set_controller(pos[1]);
    ref->set_path(pos[2]);
    ref->set_name(pos[3]);
    wr->set_value(pos[4]);
  }
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseFeatures(const std::vector<std::string>& args,
                                            rosetta::runsc::Start* out_start, std::string* error) {
  cli::FlagSet flags("runsc features");
  std::vector<std::string> pos;
  auto st = flags.Parse(args, "runsc [全局选项] features\n输出 Android 运行时的 OCI 能力 JSON。",
                        output_, &pos, error);
  if (st != cli::ParseStatus::kOk) {
    return st;
  }
  if (!pos.empty()) {
    if (error != nullptr) {
      *error = "runsc features: 不接受位置参数";
    }
    return cli::ParseStatus::kError;
  }
  out_start->mutable_features();
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseUpdate(const std::vector<std::string>& args,
                                          rosetta::runsc::Start* out_start, std::string* error) {
  cli::FlagSet flags("runsc update");
  int64_t limit = 0;
  flags.AddInt64("pids-limit", &limit, "guest cgroup v2 子组的进程与线程总数上限（正整数）");
  std::vector<std::string> pos;
  auto st = flags.Parse(args, "runsc [全局选项] update --pids-limit <上限> <容器 ID>", output_,
                        &pos, error);
  if (st != cli::ParseStatus::kOk) {
    return st;
  }
  std::string id;
  if (!RequireContainerId("update", pos, &id, error)) {
    return cli::ParseStatus::kError;
  }
  if (limit <= 0) {
    if (error != nullptr) {
      *error = "runsc update: --pids-limit 须为正整数，收到 " + std::to_string(limit);
    }
    return cli::ParseStatus::kError;
  }
  auto* upd = out_start->mutable_update_pids_limit();
  upd->set_container_id(id);
  upd->set_limit(limit);
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseRead(const std::vector<std::string>& args,
                                        rosetta::runsc::Start* out_start, std::string* error) {
  cli::FlagSet flags("runsc read");
  int64_t offset = 0;
  int64_t size = 0;
  flags.AddInt64("offset", &offset, "从文件的此字节偏移开始");
  flags.AddInt64("size", &size, "最多读取的字节数，0 表示读到 EOF");
  std::vector<std::string> pos;
  auto st = flags.Parse(
      args, "runsc [全局选项] read [--offset <偏移>] [--size <字节数>] <容器 ID> <guest 绝对路径>",
      output_, &pos, error);
  if (st != cli::ParseStatus::kOk) {
    return st;
  }
  if (pos.size() != 2 || pos[0].empty() || pos[1].empty() || pos[1][0] != '/') {
    if (error != nullptr) {
      *error = "runsc read: 需要容器 ID 和 guest 绝对路径";
    }
    return cli::ParseStatus::kError;
  }
  if (offset < 0 || size < 0) {
    if (error != nullptr) {
      *error = "runsc read: 偏移和长度须为非负整数，收到 " + std::to_string(offset) + "、" +
               std::to_string(size);
    }
    return cli::ParseStatus::kError;
  }
  auto* rf = out_start->mutable_read_file();
  rf->set_container_id(pos[0]);
  rf->set_path(pos[1]);
  rf->set_offset(offset);
  rf->set_size(size);
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseDebug(const std::vector<std::string>& args,
                                         rosetta::runsc::Start* out_start, std::string* error) {
  cli::FlagSet flags("runsc debug");
  bool stacks = false;
  bool ps = false;
  std::optional<int32_t> log_level;
  flags.AddBool("stacks", &stacks, "输出 Sentry 的 Go goroutine 栈");
  flags.AddBool("ps", &ps, "输出 guest 进程表");
  flags.AddFunc("log-level", "设置 Sentry 日志级别，warning (0)、info (1) 或 debug (2)",
                [&](const std::string& value) -> std::string {
                  std::string lower = absl::AsciiStrToLower(value);
                  if (lower == "warning" || lower == "0") {
                    log_level = 0;
                  } else if (lower == "info" || lower == "1") {
                    log_level = 1;
                  } else if (lower == "debug" || lower == "2") {
                    log_level = 2;
                  } else {
                    return "不支持的日志级别 \"" + value + "\"";
                  }
                  return "";
                });
  std::vector<std::string> pos;
  auto st = flags.Parse(
      args, "runsc [全局选项] debug [--stacks] [--ps] [--log-level warning|info|debug] <容器 ID>",
      output_, &pos, error);
  if (st != cli::ParseStatus::kOk) {
    return st;
  }
  std::string id;
  if (!RequireContainerId("debug", pos, &id, error)) {
    return cli::ParseStatus::kError;
  }
  if (!stacks && !ps && !log_level.has_value()) {
    if (error != nullptr) {
      *error = "runsc debug: 请指定 --stacks、--ps 或 --log-level";
    }
    return cli::ParseStatus::kError;
  }
  auto* dbg = out_start->mutable_debug();
  dbg->set_container_id(id);
  dbg->set_stacks(stacks);
  dbg->set_ps(ps);
  if (log_level.has_value()) {
    dbg->set_log_level(*log_level);
  }
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseList(const std::vector<std::string>& args,
                                        rosetta::runsc::Start* out_start, std::string* error) {
  cli::FlagSet flags("runsc list");
  bool quiet = false;
  std::string format = "text";
  flags.AddBool("quiet", &quiet, "只输出容器 ID，每行一个");
  flags.AddString("format", &format, "输出格式: text 或 json");
  std::vector<std::string> pos;
  auto st = flags.Parse(args, "runsc [全局选项] list [--quiet] [--format text|json]", output_, &pos,
                        error);
  if (st != cli::ParseStatus::kOk) {
    return st;
  }
  if (!pos.empty()) {
    if (error != nullptr) {
      *error = "runsc list: 不接受位置参数";
    }
    return cli::ParseStatus::kError;
  }
  auto* list = out_start->mutable_list_containers();
  if (format == "text") {
    list->set_format(rosetta::runsc::ListContainers::TEXT);
  } else if (format == "json") {
    list->set_format(rosetta::runsc::ListContainers::JSON);
  } else {
    if (error != nullptr) {
      *error = "runsc list: 不支持的格式 \"" + format + "\"";
    }
    return cli::ParseStatus::kError;
  }
  if (quiet) {
    list->set_format(rosetta::runsc::ListContainers::IDS);
  }
  return cli::ParseStatus::kOk;
}

cli::ParseStatus CommandLine::ParseControl(const std::string& name,
                                           const std::vector<std::string>& args,
                                           rosetta::runsc::Start* out_start, std::string* error) {
  std::string usage = "runsc [全局选项] " + name + " <容器 ID>";
  if (name == "start") {
    usage += "\n启动已创建的容器并立即返回；stdin EOF，输出由 Android 丢弃，容器由 delete 删除。";
  }
  cli::FlagSet flags("runsc " + name);
  std::vector<std::string> pos;
  auto st = flags.Parse(args, usage, output_, &pos, error);
  if (st != cli::ParseStatus::kOk) {
    return st;
  }
  std::string id;
  if (!RequireContainerId(name, pos, &id, error)) {
    return cli::ParseStatus::kError;
  }
  if (name == "start") {
    out_start->mutable_start_container()->set_container_id(id);
  } else if (name == "state") {
    out_start->mutable_state()->set_container_id(id);
  } else if (name == "delete") {
    out_start->mutable_delete_()->set_container_id(id);
  } else if (name == "pause") {
    out_start->mutable_pause()->set_container_id(id);
  } else if (name == "resume") {
    out_start->mutable_resume()->set_container_id(id);
  } else if (name == "wait") {
    out_start->mutable_wait()->set_container_id(id);
  } else if (name == "metric-metadata") {
    out_start->mutable_metric_metadata()->set_container_id(id);
  }
  return cli::ParseStatus::kOk;
}

}  // namespace rose::runsc
