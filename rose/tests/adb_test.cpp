#include "adb/adb.hpp"

#include <gtest/gtest.h>
#include <sys/stat.h>

#include <chrono>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <sstream>
#include <string>
#include <vector>

#include "platform/cancel.hpp"
#include "platform/process.hpp"
#include "rosetta/runsc/runsc.pb.h"

namespace rose::adb {
namespace {

class AdbFixture {
 public:
  explicit AdbFixture(const std::vector<std::string>& replies = {}) {
    auto base = std::filesystem::temp_directory_path();
    std::string tmpl = (base / "rose-adb-fixture-XXXXXX").string();
    std::vector<char> buf(tmpl.begin(), tmpl.end());
    buf.push_back('\0');
    char* res = ::mkdtemp(buf.data());
    EXPECT_NE(res, nullptr);
    dir_ = res;
    log_path_ = dir_ / "calls";

    for (size_t i = 0; i < replies.size(); ++i) {
      std::ofstream f(dir_ / ("reply-" + std::to_string(i + 1)), std::ios::binary);
      f.write(replies[i].data(), static_cast<std::streamsize>(replies[i].size()));
    }

    auto adb_script = dir_ / "adb";
    std::ofstream s(adb_script);
    s << R"(#!/bin/sh
printf '%s\n' "$*" >> "$ROSETTA_ADB_FIXTURE/calls"
serial=${ANDROID_SERIAL:-fixture-device}
if [ "$1" = '-s' ]; then serial=$2; shift 2; fi
if [ "$serial" = "$ROSETTA_ADB_REJECT_DEVICE" ]; then printf 'device not found: %s\n' "$serial" >&2; exit 1; fi
case "$1 $2" in
 'get-serialno ') printf '%s\n' "$serial" ;;
 'reverse --no-rebind')
  if [ "$ROSETTA_ADB_COLLISION" = 1 ] && [ ! -f "$ROSETTA_ADB_FIXTURE/collision" ]; then
   touch "$ROSETTA_ADB_FIXTURE/collision"; printf 'cannot rebind existing socket\n' >&2; exit 1
  fi ;;
 'reverse --remove') ;;
 'shell am') if [ "$ROSETTA_ADB_AM_ERROR" = 1 ]; then printf 'Error: service not found\n'; else printf 'Starting service: Intent\n'; fi ;;
 'shell -T')
  n=1
  if [ -f "$ROSETTA_ADB_FIXTURE/count" ]; then n=$(($(cat "$ROSETTA_ADB_FIXTURE/count")+1)); fi
  printf '%s' "$n" > "$ROSETTA_ADB_FIXTURE/count"
  cat "$ROSETTA_ADB_FIXTURE/reply-$n" ;;
 *) printf 'unexpected fixture command\n' >&2; exit 1 ;;
esac
)";
    s.close();
    ::chmod(adb_script.c_str(), 0700);

    SaveEnv("ROSETTA_ADB_FIXTURE");
    SaveEnv("ANDROID_SERIAL");
    SaveEnv("PATH");
    SaveEnv("ROSETTA_ADB_COLLISION");
    SaveEnv("ROSETTA_ADB_AM_ERROR");
    SaveEnv("ROSETTA_ADB_REJECT_DEVICE");

    ::setenv("ROSETTA_ADB_FIXTURE", dir_.c_str(), 1);
    ::setenv("ANDROID_SERIAL", "fixture-device", 1);
    std::string new_path = dir_.string();
    if (const char* old_p = std::getenv("PATH"); old_p != nullptr) {
      new_path += ":";
      new_path += old_p;
    }
    ::setenv("PATH", new_path.c_str(), 1);
    ::unsetenv("ROSETTA_ADB_COLLISION");
    ::unsetenv("ROSETTA_ADB_AM_ERROR");
    ::unsetenv("ROSETTA_ADB_REJECT_DEVICE");
  }

  ~AdbFixture() {
    for (const auto& [k, v] : saved_) {
      if (v.first) {
        ::setenv(k.c_str(), v.second.c_str(), 1);
      } else {
        ::unsetenv(k.c_str());
      }
    }
    std::error_code ec;
    std::filesystem::remove_all(dir_, ec);
  }

  std::string ReadCalls() const {
    std::ifstream f(log_path_);
    std::ostringstream ss;
    ss << f.rdbuf();
    return ss.str();
  }

 private:
  void SaveEnv(const std::string& key) {
    const char* v = std::getenv(key.c_str());
    saved_.emplace_back(key, std::make_pair(v != nullptr, v != nullptr ? std::string(v) : ""));
  }

  std::filesystem::path dir_;
  std::filesystem::path log_path_;
  std::vector<std::pair<std::string, std::pair<bool, std::string>>> saved_;
};

std::string MakeAcceptedReply() {
  rosetta::runsc::AttachResult r;
  r.mutable_accepted();
  std::string s;
  EXPECT_TRUE(r.SerializeToString(&s));
  return s;
}

std::string MakeErrorReply(const std::string& msg) {
  rosetta::runsc::AttachResult r;
  r.set_error(msg);
  std::string s;
  EXPECT_TRUE(r.SerializeToString(&s));
  return s;
}

size_t CountOccurrences(const std::string& haystack, const std::string& needle) {
  size_t count = 0;
  size_t pos = 0;
  while ((pos = haystack.find(needle, pos)) != std::string::npos) {
    ++count;
    pos += needle.size();
  }
  return count;
}

TEST(AdbBridgeTest, ConnectedBootstrapUsesOneCallAndOwnsOneReverse) {
  AdbFixture fix({MakeAcceptedReply()});
  ReverseBridge bridge;
  auto cancel = platform::CancelToken::Create();
  std::string err;
  ASSERT_TRUE(bridge.Open(cancel, 43210, &err)) << err;
  ASSERT_TRUE(bridge.Attach(cancel, "token", &err)) << err;
  ASSERT_TRUE(bridge.Close(&err)) << err;

  std::string calls = fix.ReadCalls();
  EXPECT_EQ(CountOccurrences(calls, "shell -T content read"), 1u);
  EXPECT_EQ(calls.find("shell am"), std::string::npos);
  EXPECT_NE(calls.find("-s fixture-device reverse --no-rebind tcp:43210 tcp:43210"),
            std::string::npos);
  EXPECT_NE(calls.find("-s fixture-device reverse --remove tcp:43210"), std::string::npos);
  EXPECT_EQ(calls.find("--remove-all"), std::string::npos);
  EXPECT_NE(calls.find("--uri 'content://com.github.rosetta.app.rose/attach/43210/token'"),
            std::string::npos);
}

TEST(AdbBridgeTest, FgsRequestsAreExplicitAndRejectedOnAmError) {
  AdbFixture fix;
  ReverseBridge bridge("fixture-device");
  bridge.set_device_port(43210);
  auto cancel = platform::CancelToken::Create();
  std::string err;
  ASSERT_TRUE(bridge.device().StartSupervisor(cancel, &err)) << err;
  ASSERT_TRUE(bridge.device().StartSupervisor(cancel, &err)) << err;
  EXPECT_EQ(CountOccurrences(fix.ReadCalls(), "shell am start-foreground-service"), 2u);

  ::setenv("ROSETTA_ADB_AM_ERROR", "1", 1);
  EXPECT_FALSE(bridge.device().StartSupervisor(cancel, &err));
}

TEST(AdbBridgeTest, InvalidAttachRepliesAreNotRetried) {
  const std::vector<std::string> bad_replies = {
      "",
      "Error while accessing provider",
      std::string("\x18\x01", 2),
      MakeErrorReply(""),
  };
  for (const auto& reply : bad_replies) {
    AdbFixture fix({reply});
    ReverseBridge bridge("fixture-device");
    bridge.set_device_port(43210);
    auto cancel = platform::CancelToken::Create();
    std::string err;
    EXPECT_FALSE(bridge.Attach(cancel, "token", &err));
    std::string calls = fix.ReadCalls();
    EXPECT_EQ(CountOccurrences(calls, "shell -T content read"), 1u);
    EXPECT_EQ(calls.find("shell am"), std::string::npos);
  }
}

TEST(AdbBridgeTest, ReverseCollisionRetainsOnlyAcquiredMapping) {
  AdbFixture fix;
  ::setenv("ROSETTA_ADB_COLLISION", "1", 1);
  ReverseBridge bridge;
  auto cancel = platform::CancelToken::Create();
  std::string err;
  ASSERT_TRUE(bridge.Open(cancel, 43210, &err)) << err;
  ASSERT_TRUE(bridge.Close(&err)) << err;
  std::string calls = fix.ReadCalls();
  EXPECT_EQ(CountOccurrences(calls, "reverse --no-rebind"), 2u);
  EXPECT_EQ(CountOccurrences(calls, "reverse --remove"), 1u);
  EXPECT_NE(calls.find("reverse --remove tcp:" + std::to_string(bridge.device_port())),
            std::string::npos);
}

TEST(AdbBridgeTest, AttachErrorPreservesStackTraceAndCancellationFailsFast) {
  const std::string trace =
      "java.lang.IllegalArgumentException: bad port\n"
      "\tat com.github.rosetta.core.RoseProvider.openFile(RoseProvider.kt:1)";
  AdbFixture fix({MakeErrorReply(trace)});
  ReverseBridge bridge("fixture-device");
  bridge.set_device_port(43210);
  auto cancel = platform::CancelToken::Create();
  std::string err;
  EXPECT_FALSE(bridge.Attach(cancel, "token", &err));
  EXPECT_NE(err.find(trace), std::string::npos);

  auto cancelled = platform::CancelToken::Create();
  cancelled->Cancel();
  EXPECT_FALSE(bridge.Attach(cancelled, "token", &err));
}

TEST(AdbBridgeTest, SelectedDeviceFailureAndPinning) {
  AdbFixture fix({MakeAcceptedReply()});
  ::setenv("ROSETTA_ADB_REJECT_DEVICE", "missing-device", 1);
  ReverseBridge bad("missing-device");
  auto cancel = platform::CancelToken::Create();
  std::string err;
  EXPECT_FALSE(bad.Open(cancel, 43210, &err));
  EXPECT_EQ(fix.ReadCalls(), "-s missing-device get-serialno\n");

  AdbFixture fix2({MakeAcceptedReply()});
  ReverseBridge chosen("chosen");
  ASSERT_TRUE(chosen.Open(cancel, 43210, &err)) << err;
  ::setenv("ANDROID_SERIAL", "another-device", 1);
  ASSERT_TRUE(chosen.device().StartSupervisor(cancel, &err)) << err;
  ASSERT_TRUE(chosen.Attach(cancel, "token", &err)) << err;
  ASSERT_TRUE(chosen.Close(&err)) << err;

  std::istringstream lines(fix2.ReadCalls());
  std::string line;
  while (std::getline(lines, line)) {
    if (!line.empty()) {
      EXPECT_EQ(line.rfind("-s chosen ", 0), 0u) << line;
    }
  }
}

TEST(FatApeBinaryTest, SmokeTestCompiledRoseExecutable) {
  const char* bin = std::getenv("ROSE_TEST_BINARY");
  if (bin == nullptr || bin[0] == '\0') {
    GTEST_SKIP() << "ROSE_TEST_BINARY not set";
  }
  // Verify APE header starts with MZqFpD (Cosmopolitan Fat APE polyglot magic).
  std::ifstream f(bin, std::ios::binary);
  ASSERT_TRUE(f.is_open());
  char magic[6]{};
  f.read(magic, sizeof(magic));
  EXPECT_EQ(std::string(magic, 6), "MZqFpD");

  auto cancel = platform::CancelToken::Create();
  auto ver = platform::RunProcess({bin, "runsc", "--version"}, std::chrono::milliseconds(5000),
                                  cancel, /*merge_stderr=*/false);
  EXPECT_TRUE(ver.exited);
  EXPECT_EQ(ver.exit_code, 0);
  EXPECT_NE(ver.stdout_data.find("runsc version rosetta "), std::string::npos);
  EXPECT_NE(ver.stdout_data.find("spec: 1.3.0"), std::string::npos);

  auto bad = platform::RunProcess({bin, "runsc", "--device", "phone", "list"},
                                  std::chrono::milliseconds(5000), cancel, /*merge_stderr=*/false);
  EXPECT_TRUE(bad.exited);
  EXPECT_EQ(bad.exit_code, 2);
  EXPECT_TRUE(bad.stdout_data.empty());
  EXPECT_FALSE(bad.stderr_data.empty());
}

}  // namespace
}  // namespace rose::adb
