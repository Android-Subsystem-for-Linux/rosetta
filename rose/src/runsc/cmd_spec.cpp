#include "runsc/cmd_spec.hpp"

#include <absl/strings/str_join.h>
#include <errno.h>
#include <fcntl.h>
#include <google/protobuf/descriptor.h>
#include <google/protobuf/message.h>
#include <google/protobuf/text_format.h>
#include <google/protobuf/unknown_field_set.h>
#include <unistd.h>

#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <map>
#include <sstream>
#include <string>
#include <vector>

#include "platform/fd.hpp"
#include "platform/net.hpp"
#include "platform/random.hpp"

namespace rose::runsc {

namespace {

bool HasUnknownFieldsRecursive(const google::protobuf::Message& msg) {
  const auto* refl = msg.GetReflection();
  if (!refl->GetUnknownFields(msg).empty()) {
    return true;
  }
  std::vector<const google::protobuf::FieldDescriptor*> fields;
  refl->ListFields(msg, &fields);
  for (const auto* f : fields) {
    if (f->cpp_type() != google::protobuf::FieldDescriptor::CPPTYPE_MESSAGE) {
      continue;
    }
    if (f->is_repeated()) {
      int n = refl->FieldSize(msg, f);
      for (int i = 0; i < n; ++i) {
        if (HasUnknownFieldsRecursive(refl->GetRepeatedMessage(msg, f, i))) {
          return true;
        }
      }
    } else {
      if (HasUnknownFieldsRecursive(refl->GetMessage(msg, f))) {
        return true;
      }
    }
  }
  return false;
}

bool MergeNetworkAnnotation(nlohmann::json* annotations, const std::string& network,
                            std::string* error) {
  if (network.empty()) {
    return true;
  }
  if (!annotations->is_object()) {
    *annotations = nlohmann::json::object();
  }
  auto it = annotations->find(kNetworkAnnotation);
  if (it != annotations->end()) {
    if (!it->is_string()) {
      if (error != nullptr) {
        *error = std::string("annotations.") + kNetworkAnnotation + " is not a string";
      }
      return false;
    }
    if (it->get<std::string>() != network) {
      if (error != nullptr) {
        *error = "--network=" + network + " 与 annotation " + kNetworkAnnotation + "=" +
                 it->get<std::string>() + " 冲突";
      }
      return false;
    }
  }
  (*annotations)[kNetworkAnnotation] = network;
  return true;
}

bool ApplyNetworkingOptions(nlohmann::json* spec,
                            const cloud_gvisor_sandboxexec::NetworkingOptions& net,
                            std::string* error) {
  if (net.domain_allowlist_size() + net.domain_denylist_size() != 0) {
    if (error != nullptr) {
      *error = "不支持域名规则";
    }
    return false;
  }
  if (net.port_mappings_size() != 0 && !net.enable_external_networking()) {
    if (error != nullptr) {
      *error = "端口映射需要 enable_external_networking";
    }
    return false;
  }
  if (!spec->contains("annotations") || !(*spec)["annotations"].is_object()) {
    (*spec)["annotations"] = nlohmann::json::object();
  }
  (*spec)["annotations"][kNetworkAnnotation] =
      net.enable_external_networking() ? "sandbox" : "none";

  std::vector<std::string> ports;
  for (const auto& mapping : net.port_mappings()) {
    if (mapping.host_port() == 0 || mapping.host_port() > 65535 || mapping.sandbox_port() == 0 ||
        mapping.sandbox_port() > 65535) {
      if (error != nullptr) {
        *error = "端口映射 " + std::to_string(mapping.host_port()) + ":" +
                 std::to_string(mapping.sandbox_port()) + " 超出 1 到 65535";
      }
      return false;
    }
    std::string proto;
    switch (mapping.port_mapping_type()) {
      case cloud_gvisor_sandboxexec::PortMapping::PORT_MAPPING_TYPE_TCP:
        proto = "tcp";
        break;
      case cloud_gvisor_sandboxexec::PortMapping::PORT_MAPPING_TYPE_UDP:
        proto = "udp";
        break;
      default:
        if (error != nullptr) {
          *error = "端口映射类型 " + std::to_string(mapping.port_mapping_type()) + " 不支持";
        }
        return false;
    }
    ports.push_back("127.0.0.1:" + std::to_string(mapping.host_port()) + ":" +
                    std::to_string(mapping.sandbox_port()) + "/" + proto);
  }
  if (!ports.empty()) {
    (*spec)["annotations"][kPortsAnnotation] = absl::StrJoin(ports, ",");
  }
  return true;
}

}  // namespace

std::string CleanPosixPath(std::string_view p) {
  if (p.empty()) {
    return ".";
  }
  bool rooted = (p[0] == '/');
  std::vector<std::string_view> parts;
  size_t i = 0;
  while (i < p.size()) {
    while (i < p.size() && p[i] == '/') {
      ++i;
    }
    size_t start = i;
    while (i < p.size() && p[i] != '/') {
      ++i;
    }
    if (i == start) {
      break;
    }
    std::string_view seg = p.substr(start, i - start);
    if (seg == ".") {
      continue;
    }
    if (seg == "..") {
      if (!parts.empty() && parts.back() != "..") {
        parts.pop_back();
      } else if (!rooted) {
        parts.push_back("..");
      }
    } else {
      parts.push_back(seg);
    }
  }
  std::string out;
  if (rooted) {
    out.push_back('/');
  }
  for (size_t k = 0; k < parts.size(); ++k) {
    if (k > 0) {
      out.push_back('/');
    }
    out.append(parts[k]);
  }
  return out.empty() ? "." : out;
}

bool ParseNetworkMode(std::string_view value, bool* enable_gateway, std::string* error) {
  if (value == "sandbox") {
    if (enable_gateway != nullptr) {
      *enable_gateway = true;
    }
    return true;
  }
  if (value == "none") {
    if (enable_gateway != nullptr) {
      *enable_gateway = false;
    }
    return true;
  }
  if (value == "host") {
    if (error != nullptr) {
      *error = "不支持 host 网络：Android 的 App UID 不能接管宿主网卡";
    }
    return false;
  }
  if (error != nullptr) {
    *error = "未知的网络模式 \"" + std::string(value) + "\"，可用 sandbox 或 none";
  }
  return false;
}

bool ApplyNetworkToBundleJson(const std::string& spec_json, const std::string& network,
                              std::string* out_json, std::string* error) {
  if (network.empty()) {
    *out_json = spec_json;
    return true;
  }
  nlohmann::json doc;
  try {
    doc = nlohmann::json::parse(spec_json);
  } catch (const nlohmann::json::exception& e) {
    if (error != nullptr) {
      *error = e.what();
    }
    return false;
  }
  if (!doc.is_object()) {
    if (error != nullptr) {
      *error = "config.json is not an object";
    }
    return false;
  }
  nlohmann::json annotations = nlohmann::json::object();
  if (doc.contains("annotations") && !doc["annotations"].is_null()) {
    if (!doc["annotations"].is_object()) {
      if (error != nullptr) {
        *error = "annotations: must be a JSON object";
      }
      return false;
    }
    for (const auto& [k, v] : doc["annotations"].items()) {
      if (!v.is_string()) {
        if (error != nullptr) {
          *error = "annotations: value for \"" + k + "\" must be a string";
        }
        return false;
      }
    }
    annotations = doc["annotations"];
  }
  if (!MergeNetworkAnnotation(&annotations, network, error)) {
    return false;
  }
  doc["annotations"] = std::move(annotations);
  *out_json = doc.dump();
  return true;
}

nlohmann::json BuildBaseOciSpec(const std::string& rootfs, const std::string& cwd,
                                const std::vector<std::string>& args) {
  return nlohmann::json{
      {"ociVersion", "1.0.2"},
      {"root", {{"path", rootfs}, {"readonly", true}}},
      {"process",
       {{"args", args},
        {"cwd", cwd},
        {"env", nlohmann::json::array(
                    {"PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"})}}},
      {"mounts", nlohmann::json::array({
                     {{"destination", "/proc"}, {"type", "proc"}, {"source", "proc"}},
                     {{"destination", "/dev"}, {"type", "devtmpfs"}, {"source", "devtmpfs"}},
                     {{"destination", "/dev/pts"}, {"type", "devpts"}, {"source", "devpts"}},
                     {{"destination", "/tmp"}, {"type", "tmpfs"}, {"source", "tmpfs"}},
                 })},
      {"linux",
       {{"namespaces", nlohmann::json::array({
                           {{"type", "pid"}},
                           {{"type", "mount"}},
                           {{"type", "uts"}},
                           {{"type", "ipc"}},
                           {{"type", "network"}},
                       })}}},
  };
}

bool WriteSpecFile(const std::string& bundle_dir, const nlohmann::json& spec, std::string* error) {
  std::string data = spec.dump(2) + "\n";
  std::string path = (std::filesystem::path(bundle_dir) / "config.json").string();
  platform::UniqueFd fd(::open(path.c_str(), O_WRONLY | O_CREAT | O_EXCL, 0644));
  if (!fd) {
    if (error != nullptr) {
      *error = "runsc spec: 创建 \"" + path + "\": " + std::strerror(errno);
    }
    return false;
  }
  std::string write_err;
  if (!platform::WriteAllBlocking(fd.get(), data.data(), data.size(), &write_err)) {
    if (error != nullptr) {
      *error = "runsc spec: 写入 \"" + path + "\": " + write_err;
    }
    return false;
  }
  return true;
}

bool ReadSandboxOptionsFile(const std::string& path, cloud_gvisor_sandboxexec::SandboxOptions* opts,
                            std::string* error) {
  std::ifstream file(path, std::ios::binary);
  if (!file.is_open()) {
    if (error != nullptr) {
      *error = "runsc sandboxexec: open \"" + path + "\" failed";
    }
    return false;
  }
  std::ostringstream ss;
  ss << file.rdbuf();
  std::string data = ss.str();

  opts->Clear();
  if (google::protobuf::TextFormat::ParseFromString(data, opts)) {
    return true;
  }
  opts->Clear();
  if (!opts->ParseFromString(data)) {
    if (error != nullptr) {
      *error = "runsc sandboxexec: 解析 \"" + path + "\": neither valid textproto nor binary proto";
    }
    return false;
  }
  if (HasUnknownFieldsRecursive(*opts)) {
    if (error != nullptr) {
      *error = "runsc sandboxexec: \"" + path + "\" 包含未知的 Protobuf 字段";
    }
    return false;
  }
  return true;
}

bool ApplySandboxOptions(nlohmann::json* spec, const cloud_gvisor_sandboxexec::SandboxOptions& opts,
                         std::string* error) {
  if (!opts.stdout_file().empty() || !opts.stderr_file().empty() || opts.has_debug_options() ||
      opts.start_timeout_ms() != 0) {
    if (error != nullptr) {
      *error = "不支持 stdout_file、stderr_file、debug_options 或 start_timeout_ms";
    }
    return false;
  }
  if (opts.has_networking_options()) {
    if (!ApplyNetworkingOptions(spec, opts.networking_options(), error)) {
      return false;
    }
  }

  std::map<std::string, std::string> env_map;
  for (const auto& env : opts.env_vars()) {
    const std::string& name = env.name();
    if (name.empty() || name.find('=') != std::string::npos ||
        name.find('\0') != std::string::npos) {
      if (error != nullptr) {
        *error = "无效的环境变量名 \"" + name + "\"";
      }
      return false;
    }
    switch (env.policy_or_value_case()) {
      case cloud_gvisor_sandboxexec::EnvVar::kValue:
        env_map[name] = env.value();
        break;
      case cloud_gvisor_sandboxexec::EnvVar::kPolicy:
        switch (env.policy()) {
          case cloud_gvisor_sandboxexec::EnvVar::ENV_VAR_POLICY_FORWARD:
            if (const char* val = std::getenv(name.c_str()); val != nullptr) {
              env_map[name] = val;
            }
            break;
          case cloud_gvisor_sandboxexec::EnvVar::ENV_VAR_POLICY_UNSET:
            env_map.erase(name);
            break;
          default:
            if (error != nullptr) {
              *error =
                  "环境变量 \"" + name + "\" 的策略 " + std::to_string(env.policy()) + " 不支持";
            }
            return false;
        }
        break;
      case cloud_gvisor_sandboxexec::EnvVar::POLICY_OR_VALUE_NOT_SET:
      default:
        if (error != nullptr) {
          *error = "环境变量 \"" + name + "\" 缺少值或策略";
        }
        return false;
    }
  }

  nlohmann::json env_arr = nlohmann::json::array();
  for (const auto& [k, v] : env_map) {
    env_arr.push_back(k + "=" + v);
  }
  (*spec)["process"]["env"] = std::move(env_arr);

  for (const auto& mount : opts.mounts()) {
    std::string target = CleanPosixPath(mount.target());
    if (target.empty() || target[0] != '/' || target == "/") {
      if (error != nullptr) {
        *error = "无效的挂载目标 \"" + mount.target() + "\"；根目录用 --rootfs 指定";
      }
      return false;
    }
    nlohmann::json m{{"destination", target}};
    if (mount.has_host_mount()) {
      const auto& host = mount.host_mount();
      if (host.host_path().empty() || host.host_path()[0] != '/') {
        if (error != nullptr) {
          *error = "bind 源 \"" + host.host_path() + "\" 不是 Android 绝对路径";
        }
        return false;
      }
      m["type"] = "bind";
      m["source"] = host.host_path();
      if (!host.has_options() || !host.options().passthrough()) {
        m["options"] = nlohmann::json::array({"ro"});
      }
    } else if (mount.has_sandbox_tmpfs_mount()) {
      m["type"] = "tmpfs";
      m["source"] = "tmpfs";
    } else {
      if (error != nullptr) {
        *error = "挂载 \"" + target + "\" 缺少 host_mount 或 sandbox_tmpfs_mount";
      }
      return false;
    }
    (*spec)["mounts"].push_back(std::move(m));
  }
  return true;
}

bool BuildRunFromSpec(const std::string& name, nlohmann::json spec, const std::string& network,
                      bool detach, rosetta::runsc::Start* out_start, std::string* retained_id,
                      std::string* error) {
  if (!network.empty()) {
    nlohmann::json annotations =
        spec.contains("annotations") ? spec["annotations"] : nlohmann::json::object();
    std::string net_err;
    if (!MergeNetworkAnnotation(&annotations, network, &net_err)) {
      if (error != nullptr) {
        *error = "runsc " + name + ": " + net_err;
      }
      return false;
    }
    spec["annotations"] = std::move(annotations);
  }
  std::string rand_err;
  auto suffix = platform::RandomTokenHex(&rand_err);
  if (!suffix.has_value()) {
    if (error != nullptr) {
      *error = "runsc " + name + ": 生成容器 ID: " + rand_err;
    }
    return false;
  }
  std::string id = name + "-" + *suffix;
  if (detach && retained_id != nullptr) {
    *retained_id = id;
  }
  auto* run = out_start->mutable_run();
  run->mutable_container()->set_container_id(id);
  run->mutable_container()->set_spec_json(spec.dump());
  run->set_detach(detach);
  return true;
}

}  // namespace rose::runsc
