#include <gtest/gtest.h>
#include <mbedtls/md.h>

#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <nlohmann/json.hpp>
#include <sstream>
#include <string>
#include <vector>

#include "rose_app.hpp"
#include "runsc/cmd_line.hpp"
#include "runsc/cmd_spec.hpp"
#include "runsc/cmd_statefile.hpp"
#include "sandboxexec/proto/sandbox_options.pb.h"

namespace rose {
namespace {

class TempDir {
 public:
  TempDir() {
    auto base = std::filesystem::temp_directory_path();
    std::string tmpl = (base / "rose-cli-test-XXXXXX").string();
    std::vector<char> buf(tmpl.begin(), tmpl.end());
    buf.push_back('\0');
    char* res = ::mkdtemp(buf.data());
    EXPECT_NE(res, nullptr);
    path_ = res ? std::filesystem::path(res) : base;
  }
  ~TempDir() {
    std::error_code ec;
    std::filesystem::remove_all(path_, ec);
  }
  const std::filesystem::path& path() const {
    return path_;
  }

 private:
  std::filesystem::path path_;
};

class ScopedEnv {
 public:
  ScopedEnv(std::string key, const char* value) : key_(std::move(key)) {
    const char* cur = std::getenv(key_.c_str());
    if (cur != nullptr) {
      had_old_ = true;
      old_ = cur;
    }
    if (value != nullptr) {
      ::setenv(key_.c_str(), value, 1);
    } else {
      ::unsetenv(key_.c_str());
    }
  }
  ~ScopedEnv() {
    if (had_old_) {
      ::setenv(key_.c_str(), old_.c_str(), 1);
    } else {
      ::unsetenv(key_.c_str());
    }
  }

 private:
  std::string key_;
  bool had_old_ = false;
  std::string old_;
};

std::string MakeStatefileBytes(const std::string& json_meta, const std::string& key) {
  std::string out("gVisorSF", 8);
  uint64_t len = json_meta.size();
  for (int i = 7; i >= 0; --i) {
    out.push_back(static_cast<char>((len >> (i * 8)) & 0xFF));
  }
  out.append(json_meta);
  if (!key.empty()) {
    unsigned char mac[32]{};
    const auto* md = mbedtls_md_info_from_type(MBEDTLS_MD_SHA256);
    EXPECT_EQ(mbedtls_md_hmac(md, reinterpret_cast<const unsigned char*>(key.data()), key.size(),
                              reinterpret_cast<const unsigned char*>(out.data()), out.size(), mac),
              0);
    out.append(reinterpret_cast<const char*>(mac), sizeof(mac));
  }
  return out;
}

TEST(RootCliTest, RootCommandLinesAndExitCodes) {
  ScopedEnv env("ANDROID_SERIAL", "environment-device");
  struct Case {
    std::string name;
    std::vector<std::string> args;
    int code;
    std::string stdout_sub;
    std::string stderr_sub;
  };
  const std::vector<Case> cases = {
      {"help", {"--help"}, 0, "rose [--device <序列号>] <命令> [选项] [参数]", ""},
      {"help_docker", {"--help"}, 0, "docker  把设备的 Docker Engine 转发到本机", ""},
      {"version", {"runsc", "--version"}, 0, "runsc version rosetta ", ""},
      {"docker_help", {"docker", "--help"}, 0, "", "rose docker"},
      {"docker_device_misplaced",
       {"docker", "--device", "phone"},
       2,
       "",
       "flag provided but not defined"},
      {"runsc_device_misplaced",
       {"runsc", "--device", "phone", "list"},
       2,
       "",
       "flag provided but not defined"},
      {"network_misplaced",
       {"--network", "none", "runsc", "list"},
       2,
       "",
       "flag provided but not defined"},
      {"empty_device", {"--device=", "runsc", "list"}, 2, "", "设备序列号不能为空"},
      {"missing_command", {}, 2, "", "缺命令"},
      {"unknown_command", {"bogus"}, 2, "", "未知命令 \"bogus\""},
  };

  for (const auto& tc : cases) {
    std::ostringstream out;
    std::ostringstream err;
    int code = RunRose(tc.args, -1, &out, &err);
    EXPECT_EQ(code, tc.code) << tc.name << " out=" << out.str() << " err=" << err.str();
    if (!tc.stdout_sub.empty()) {
      EXPECT_NE(out.str().find(tc.stdout_sub), std::string::npos) << tc.name << ": " << out.str();
    }
    if (!tc.stderr_sub.empty()) {
      EXPECT_NE(err.str().find(tc.stderr_sub), std::string::npos) << tc.name << ": " << err.str();
    }
  }
}

TEST(RootCliTest, PreservesGuestArgumentsAndEnvDevice) {
  std::vector<std::string> guest = {"exec", "demo", "--", "app", "--device", "guest", "--help", ""};
  std::vector<std::string> full = {"--device", "phone", "runsc"};
  full.insert(full.end(), guest.begin(), guest.end());

  RootCommand cmd;
  cmd.device = "environment-device";
  std::ostringstream out;
  std::string err;
  ASSERT_EQ(cmd.Parse(full, &out, &err), cli::ParseStatus::kOk) << err;
  EXPECT_EQ(cmd.device, "phone");
  EXPECT_EQ(cmd.subcommand, "runsc");
  EXPECT_EQ(cmd.args, guest);

  RootCommand env_cmd;
  env_cmd.device = "environment-device";
  ASSERT_EQ(env_cmd.Parse({"runsc", "list"}, &out, &err), cli::ParseStatus::kOk) << err;
  EXPECT_EQ(env_cmd.device, "environment-device");
  EXPECT_EQ(env_cmd.args, std::vector<std::string>({"list"}));
}

TEST(RunscCliTest, LifecycleExecKillPsAndInvalidArgs) {
  TempDir dir;
  std::ofstream(dir.path() / "config.json") << "{}";

  std::ostringstream out;
  rosetta::runsc::Start start;
  std::string err;

  runsc::CommandLine cmd(&out);
  ASSERT_EQ(cmd.Parse({"run", "--bundle", dir.path().string(), "--detach", "c"}, &start, &err),
            cli::ParseStatus::kOk)
      << err;
  EXPECT_EQ(start.run().container().container_id(), "c");
  EXPECT_EQ(start.run().container().spec_json(), "{}");
  EXPECT_EQ(start.run().container().bundle_path(), dir.path().string());
  EXPECT_TRUE(start.run().detach());

  ASSERT_EQ(cmd.Parse({"create", "--bundle", dir.path().string(), "c"}, &start, &err),
            cli::ParseStatus::kOk)
      << err;
  EXPECT_EQ(start.create().container_id(), "c");

  ASSERT_EQ(cmd.Parse({"start", "c"}, &start, &err), cli::ParseStatus::kOk) << err;
  EXPECT_EQ(start.start_container().container_id(), "c");

  // exec with repeated --env and guest options verbatim.
  const std::vector<std::string> guest_argv = {
      "/bin/program", "--device", "guest-device", "--help", "", "two words", "--"};
  std::vector<std::string> exec_args = {
      "exec", "--cwd=/guest", "--env", "LANG=C", "--env=X=two words=雪", "--env", "X=", "c", "--"};
  exec_args.insert(exec_args.end(), guest_argv.begin(), guest_argv.end());
  ASSERT_EQ(cmd.Parse(exec_args, &start, &err), cli::ParseStatus::kOk) << err;
  const auto& ov = start.exec().request().overrides();
  EXPECT_EQ(ov.cwd(), "/guest");
  ASSERT_EQ(ov.env_size(), 3);
  EXPECT_EQ(ov.env(0), "LANG=C");
  EXPECT_EQ(ov.env(1), "X=two words=雪");
  EXPECT_EQ(ov.env(2), "X=");
  ASSERT_EQ(static_cast<size_t>(ov.argv_size()), guest_argv.size());
  for (size_t i = 0; i < guest_argv.size(); ++i) {
    EXPECT_EQ(ov.argv(static_cast<int>(i)), guest_argv[i]);
  }

  // kill with Linux generic signal numbers.
  ASSERT_EQ(cmd.Parse({"kill", "c"}, &start, &err), cli::ParseStatus::kOk) << err;
  EXPECT_EQ(start.kill().signal(), 15);
  EXPECT_FALSE(start.kill().all());
  ASSERT_EQ(cmd.Parse({"kill", "--all", "c", "KILL"}, &start, &err), cli::ParseStatus::kOk) << err;
  EXPECT_EQ(start.kill().signal(), 9);
  EXPECT_TRUE(start.kill().all());
  ASSERT_EQ(cmd.Parse({"kill", "--all=false", "c", "SIGUSR1"}, &start, &err), cli::ParseStatus::kOk)
      << err;
  EXPECT_EQ(start.kill().signal(), 10);
  EXPECT_FALSE(start.kill().all());

  // checkpoint, restore, ps, profile, trace, network.
  ASSERT_EQ(
      cmd.Parse({"checkpoint", "--image-path=/data/cp", "--leave-running", "c"}, &start, &err),
      cli::ParseStatus::kOk)
      << err;
  EXPECT_EQ(start.checkpoint().image_path(), "/data/cp");
  EXPECT_TRUE(start.checkpoint().leave_running());

  ASSERT_EQ(cmd.Parse({"restore", "--bundle", dir.path().string(), "--image-path", "/data/cp",
                       "--detach=true", "c"},
                      &start, &err),
            cli::ParseStatus::kOk)
      << err;
  EXPECT_TRUE(start.restore().detach());

  ASSERT_EQ(cmd.Parse({"ps", "--format=json", "c"}, &start, &err), cli::ParseStatus::kOk) << err;
  EXPECT_EQ(start.ps().format(), rosetta::runsc::Ps::JSON);

  ASSERT_EQ(cmd.Parse({"profile", "cpu", "--duration", "5s", "--output", "/tmp/p.out", "c"}, &start,
                      &err),
            cli::ParseStatus::kOk)
      << err;
  EXPECT_EQ(start.profile().request().kind(), rosetta::hosted::ProfileRequest::CPU);
  EXPECT_EQ(start.profile().request().duration_nanos(), 5000000000LL);
  EXPECT_EQ(cmd.stdout_path(), "/tmp/p.out");

  // Help does not read missing bundle.
  std::ostringstream help_out;
  runsc::CommandLine help_cmd(&help_out);
  EXPECT_EQ(help_cmd.Parse({"run", "--bundle", "/does-not-exist", "--help"}, &start, &err),
            cli::ParseStatus::kHelp);
  EXPECT_FALSE(help_out.str().empty());

  // Network annotation injection & conflict detection.
  ASSERT_EQ(
      cmd.Parse({"--network", "none", "run", "--bundle", dir.path().string(), "c"}, &start, &err),
      cli::ParseStatus::kOk)
      << err;
  auto injected = nlohmann::json::parse(start.run().container().spec_json());
  EXPECT_EQ(injected["annotations"][runsc::kNetworkAnnotation], "none");

  std::ofstream(dir.path() / "config.json")
      << R"({"annotations":{"dev.gvisor.flag.network":"sandbox"}})";
  EXPECT_EQ(
      cmd.Parse({"--network", "none", "run", "--bundle", dir.path().string(), "c"}, &start, &err),
      cli::ParseStatus::kError);

  // Invalid argument matrix.
  const std::vector<std::vector<std::string>> invalid = {
      {},
      {"--network", "host", "list"},
      {"status", "c"},
      {"help", "run", "exec"},
      {"list", "--device", "phone"},
      {"list", "--quiet", "--format=yaml"},
      {"list", "extra"},
      {"state", ""},
      {"pause", "c", "extra"},
      {"run", "--bundle", (dir.path() / "missing").string(), "c"},
      {"run", "c", "--detach"},
      {"exec", "c", "--"},
      {"exec", "--cwd", "relative", "c", "/bin/sh"},
      {"exec", "--env", "NO_EQ", "c", "/bin/sh"},
      {"kill", "c", "NOPE"},
      {"ps", "--format", "yaml", "c"},
      {"checkpoint", "c"},
      {"restore", "c"},
      {"profile", "cpu", "--duration", "0s", "c"},
      {"update", "--pids-limit", "0", "c"},
      {"debug", "c"},
      {"port-forward", "--stream", "/tmp/s.sock", "c", "8080:8080"},
      {"metric-server", "--listen", "8.8.8.8:8080"},
      {"metric-server", "--exporter-prefix", "1bad"},
  };
  for (const auto& args : invalid) {
    EXPECT_EQ(cmd.Parse(args, &start, &err), cli::ParseStatus::kError);
  }
}

TEST(RunscCliTest, SpecCreatesBundleAndNeverOverwrites) {
  TempDir dir;
  std::ostringstream out;
  rosetta::runsc::Start start;
  std::string err;

  runsc::CommandLine cmd(&out);
  ASSERT_EQ(cmd.Parse({"spec", "--bundle", dir.path().string(), "--rootfs", "/android/root",
                       "--cwd", "/tmp", "--", "/bin/program", "--help", "", "two words 雪"},
                      &start, &err),
            cli::ParseStatus::kOk)
      << err;
  ASSERT_TRUE(cmd.local_action());
  EXPECT_FALSE(std::filesystem::exists(dir.path() / "config.json"));
  ASSERT_TRUE(cmd.local_action()(&err)) << err;

  std::ifstream ifs(dir.path() / "config.json");
  auto spec = nlohmann::json::parse(ifs);
  EXPECT_EQ(spec["ociVersion"], "1.0.2");
  EXPECT_EQ(spec["root"]["path"], "/android/root");
  EXPECT_TRUE(spec["root"]["readonly"].get<bool>());
  EXPECT_EQ(spec["process"]["cwd"], "/tmp");
  EXPECT_EQ(spec["process"]["args"],
            nlohmann::json::array({"/bin/program", "--help", "", "two words 雪"}));

  // Existing config.json must fail without overwriting.
  EXPECT_FALSE(cmd.local_action()(&err));
}

TEST(RunscCliTest, SandboxExecTextprotoBinaryAndUnknownFields) {
  TempDir dir;
  ScopedEnv fwd("ROSE_TEST_FWD", "from-host");

  auto text_path = dir.path() / "opts.textproto";
  std::ofstream(text_path) << R"(
    networking_options {
      enable_external_networking: true
      port_mappings { host_port: 8080 sandbox_port: 80 port_mapping_type: PORT_MAPPING_TYPE_TCP }
      port_mappings { host_port: 5353 sandbox_port: 53 port_mapping_type: PORT_MAPPING_TYPE_UDP }
    }
    env_vars { name: "FOO" value: "bar" }
    env_vars { name: "ROSE_TEST_FWD" policy: ENV_VAR_POLICY_FORWARD }
    env_vars { name: "DROP" value: "x" }
    env_vars { name: "DROP" policy: ENV_VAR_POLICY_UNSET }
    mounts { target: "/data/ro" host_mount { host_path: "/android/ro" } }
    mounts { target: "/data/rw" host_mount { host_path: "/android/rw" options { passthrough: true } } }
    mounts { target: "/scratch" sandbox_tmpfs_mount {} }
  )";

  std::ostringstream out;
  rosetta::runsc::Start start;
  std::string err;
  runsc::CommandLine cmd(&out);
  ASSERT_EQ(cmd.Parse({"sandboxexec", "--rootfs", "/android/root", "--options", text_path.string(),
                       "--", "/bin/app", "arg1"},
                      &start, &err),
            cli::ParseStatus::kOk)
      << err;
  EXPECT_TRUE(start.run().detach());
  EXPECT_FALSE(cmd.retained_id().empty());
  auto spec = nlohmann::json::parse(start.run().container().spec_json());
  EXPECT_EQ(spec["annotations"][runsc::kNetworkAnnotation], "sandbox");
  EXPECT_EQ(spec["annotations"][runsc::kPortsAnnotation],
            "127.0.0.1:8080:80/tcp,127.0.0.1:5353:53/udp");
  EXPECT_EQ(spec["process"]["env"], nlohmann::json::array({"FOO=bar", "ROSE_TEST_FWD=from-host"}));

  // Binary protobuf with unknown field must be rejected.
  auto bad_bin = dir.path() / "unknown.pb";
  {
    std::ofstream f(bad_bin, std::ios::binary);
    // Field 99 varint 1 -> tag (99 << 3) | 0 = 792 -> varint bytes 0x98 0x06, value 0x01
    const char bytes[] = {'\x98', '\x06', '\x01'};
    f.write(bytes, sizeof(bytes));
  }
  EXPECT_EQ(cmd.Parse({"sandboxexec", "--rootfs", "/android/root", "--options", bad_bin.string(),
                       "--", "/bin/app"},
                      &start, &err),
            cli::ParseStatus::kError);
  EXPECT_NE(err.find("未知"), std::string::npos);
}

TEST(RunscCliTest, StatefileAndTraceCreate) {
  TempDir dir;
  auto sf_path = dir.path() / "state.img";
  const std::string key = "secret-hmac-key";
  std::string raw = MakeStatefileBytes(R"({"b":"two","a":"one"})", key);
  {
    std::ofstream f(sf_path, std::ios::binary);
    f.write(raw.data(), static_cast<std::streamsize>(raw.size()));
  }

  std::ostringstream out;
  rosetta::runsc::Start start;
  std::string err;
  runsc::CommandLine cmd(&out);
  ASSERT_EQ(cmd.Parse({"statefile", "--key", key, sf_path.string()}, &start, &err),
            cli::ParseStatus::kOk)
      << err;
  ASSERT_TRUE(cmd.local_action()(&err)) << err;
  EXPECT_EQ(out.str(), "a\nb\n");

  out.str("");
  ASSERT_EQ(cmd.Parse({"statefile", "--get", "b", "--key", key, sf_path.string()}, &start, &err),
            cli::ParseStatus::kOk)
      << err;
  ASSERT_TRUE(cmd.local_action()(&err)) << err;
  EXPECT_EQ(out.str(), "two\n");

  // Wrong key fails HMAC verification.
  ASSERT_EQ(cmd.Parse({"statefile", "--key", "wrong-key", sf_path.string()}, &start, &err),
            cli::ParseStatus::kOk);
  EXPECT_FALSE(cmd.local_action()(&err));

  // Trace create parses ProtoJSON.
  auto trace_cfg = dir.path() / "trace.json";
  std::ofstream(trace_cfg)
      << R"({"name":"s1","ignore_missing":true,"points":[{"name":"syscall/openat/enter"}]})";
  ASSERT_EQ(
      cmd.Parse({"trace", "create", "--config", trace_cfg.string(), "--force", "c1"}, &start, &err),
      cli::ParseStatus::kOk)
      << err;
  EXPECT_EQ(start.trace().container_id(), "c1");
  EXPECT_TRUE(start.trace().create().force());
  EXPECT_EQ(start.trace().create().session().name(), "s1");
  EXPECT_TRUE(start.trace().create().session().ignore_missing());
}

}  // namespace
}  // namespace rose
