#pragma once

#include <cstdint>
#include <functional>
#include <iostream>
#include <optional>
#include <string>
#include <vector>

#include "cli/flags.hpp"
#include "rosetta/runsc/runsc.pb.h"
#include "runsc/cmd_metric_server.hpp"
#include "runsc/cmd_port_forward.hpp"

namespace rose::runsc {

// Parses one `runsc` command line into either a local action, metric-server config,
// port-forward config, or a RunscEdge Start protobuf command.
class CommandLine {
 public:
  explicit CommandLine(std::ostream* output = &std::cout, std::string device = "")
      : output_(output), device_(std::move(device)) {}

  cli::ParseStatus Parse(const std::vector<std::string>& args, rosetta::runsc::Start* out_start,
                         std::string* error);

  const std::string& device() const {
    return device_;
  }
  const std::string& stdout_path() const {
    return stdout_path_;
  }
  const std::string& retained_id() const {
    return retained_id_;
  }
  const std::function<bool(std::string*)>& local_action() const {
    return local_;
  }
  const std::optional<PortForwardConfig>& port_forward() const {
    return forward_;
  }
  const std::optional<MetricServerConfig>& metric_server() const {
    return metric_server_;
  }

  static bool ParseLinuxSignal(const std::string& value, int32_t* out_signal, std::string* error);
  static bool IsValidContainerId(const std::string& id);

 private:
  cli::ParseStatus ParseCommand(const std::string& name, const std::vector<std::string>& args,
                                const cli::FlagSet& global_flags, rosetta::runsc::Start* out_start,
                                std::string* error);
  cli::ParseStatus ParseFlagsCommand(const cli::FlagSet& global_flags,
                                     const std::vector<std::string>& args, std::string* error);
  cli::ParseStatus ParseRun(const std::vector<std::string>& args, rosetta::runsc::Start* out_start,
                            std::string* error);
  cli::ParseStatus ParseCreate(const std::vector<std::string>& args,
                               rosetta::runsc::Start* out_start, std::string* error);
  cli::ParseStatus ParseCheckpoint(const std::vector<std::string>& args,
                                   rosetta::runsc::Start* out_start, std::string* error);
  cli::ParseStatus ParseRestore(const std::vector<std::string>& args,
                                rosetta::runsc::Start* out_start, std::string* error);
  cli::ParseStatus ParseExec(const std::vector<std::string>& args, rosetta::runsc::Start* out_start,
                             std::string* error);
  cli::ParseStatus ParseKill(const std::vector<std::string>& args, rosetta::runsc::Start* out_start,
                             std::string* error);
  cli::ParseStatus ParsePs(const std::vector<std::string>& args, rosetta::runsc::Start* out_start,
                           std::string* error);
  cli::ParseStatus ParseUsage(const std::vector<std::string>& args,
                              rosetta::runsc::Start* out_start, std::string* error);
  cli::ParseStatus ParseEvents(const std::vector<std::string>& args,
                               rosetta::runsc::Start* out_start, std::string* error);
  cli::ParseStatus ParseCgroupControl(const std::string& name, const std::vector<std::string>& args,
                                      rosetta::runsc::Start* out_start, std::string* error);
  cli::ParseStatus ParseFeatures(const std::vector<std::string>& args,
                                 rosetta::runsc::Start* out_start, std::string* error);
  cli::ParseStatus ParseUpdate(const std::vector<std::string>& args,
                               rosetta::runsc::Start* out_start, std::string* error);
  cli::ParseStatus ParseRead(const std::vector<std::string>& args, rosetta::runsc::Start* out_start,
                             std::string* error);
  cli::ParseStatus ParseDebug(const std::vector<std::string>& args,
                              rosetta::runsc::Start* out_start, std::string* error);
  cli::ParseStatus ParseList(const std::vector<std::string>& args, rosetta::runsc::Start* out_start,
                             std::string* error);
  cli::ParseStatus ParseControl(const std::string& name, const std::vector<std::string>& args,
                                rosetta::runsc::Start* out_start, std::string* error);

  // Implemented in cmd_line_sub.cpp.
  cli::ParseStatus ParseSpec(const std::vector<std::string>& args, std::string* error);
  cli::ParseStatus ParseDo(const std::vector<std::string>& args, rosetta::runsc::Start* out_start,
                           std::string* error);
  cli::ParseStatus ParseSandboxExec(const std::vector<std::string>& args,
                                    rosetta::runsc::Start* out_start, std::string* error);
  cli::ParseStatus ParseStatefile(const std::vector<std::string>& args, std::string* error);
  cli::ParseStatus ParseProfile(const std::vector<std::string>& args,
                                rosetta::runsc::Start* out_start, std::string* error);
  cli::ParseStatus ParseMetricExport(const std::vector<std::string>& args,
                                     rosetta::runsc::Start* out_start, std::string* error);
  cli::ParseStatus ParseMetricServer(const std::vector<std::string>& args, std::string* error);
  cli::ParseStatus ParsePortForward(const std::vector<std::string>& args,
                                    rosetta::runsc::Start* out_start, std::string* error);
  cli::ParseStatus ParseCpuFeatures(const std::vector<std::string>& args,
                                    rosetta::runsc::Start* out_start, std::string* error);
  cli::ParseStatus ParsePlatforms(const std::vector<std::string>& args,
                                  rosetta::runsc::Start* out_start, std::string* error);
  cli::ParseStatus ParseSyscalls(const std::vector<std::string>& args,
                                 rosetta::runsc::Start* out_start, std::string* error);

  bool RequireContainerId(const std::string& cmd, const std::vector<std::string>& args,
                          std::string* id, std::string* error) const;
  bool ReadBundle(const std::string& cmd, const std::string& bundle,
                  const std::vector<std::string>& args, rosetta::runsc::ContainerConfig* out,
                  std::string* error) const;

  std::ostream* output_;
  std::string device_;
  std::string network_;
  std::string stdout_path_;
  std::string retained_id_;
  std::function<bool(std::string*)> local_;
  std::optional<PortForwardConfig> forward_;
  std::optional<MetricServerConfig> metric_server_;
};

}  // namespace rose::runsc
