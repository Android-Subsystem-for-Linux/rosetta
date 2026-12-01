#pragma once

#include <map>
#include <nlohmann/json.hpp>
#include <string>
#include <string_view>
#include <vector>

#include "rosetta/runsc/runsc.pb.h"
#include "sandboxexec/proto/sandbox_options.pb.h"

namespace rose::runsc {

inline constexpr const char* kNetworkAnnotation = "dev.gvisor.flag.network";
inline constexpr const char* kPortsAnnotation = "dev.rosetta.network.ports";

// Validates `--network` (`sandbox` or `none`; rejects `host`).
bool ParseNetworkMode(std::string_view value, bool* enable_gateway, std::string* error);

// Applies global `--network` into an existing OCI config.json while preserving all other fields.
bool ApplyNetworkToBundleJson(const std::string& spec_json, const std::string& network,
                              std::string* out_json, std::string* error);

// Builds default OCI 1.0.2 runtime spec JSON matching runsc spec / do / sandboxexec.
nlohmann::json BuildBaseOciSpec(const std::string& rootfs, const std::string& cwd,
                                const std::vector<std::string>& args);

// Writes `config.json` inside `bundle_dir` using O_EXCL (never overwrites existing files).
bool WriteSpecFile(const std::string& bundle_dir, const nlohmann::json& spec, std::string* error);

// Reads a SandboxOptions file (textproto first, then binary protobuf rejecting unknown fields).
bool ReadSandboxOptionsFile(const std::string& path, cloud_gvisor_sandboxexec::SandboxOptions* opts,
                            std::string* error);

// Applies SandboxOptions into a base OCI spec JSON.
bool ApplySandboxOptions(nlohmann::json* spec, const cloud_gvisor_sandboxexec::SandboxOptions& opts,
                         std::string* error);

// Builds a Start_Run protobuf for `do` / `sandboxexec`, merging global `--network`.
bool BuildRunFromSpec(const std::string& name, nlohmann::json spec, const std::string& network,
                      bool detach, rosetta::runsc::Start* out_start, std::string* retained_id,
                      std::string* error);

// Cleans a POSIX path (matching Go path.Clean) for guest mount targets.
std::string CleanPosixPath(std::string_view p);

}  // namespace rose::runsc
