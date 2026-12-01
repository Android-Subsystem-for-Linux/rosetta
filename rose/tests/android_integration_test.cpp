#include <gtest/gtest.h>

#include <atomic>
#include <chrono>
#include <cstdlib>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "adb/adb.hpp"
#include "grpc/h2_server.hpp"
#include "platform/cancel.hpp"
#include "platform/process.hpp"
#include "platform/random.hpp"
#include "rosetta/runsc/runsc.pb.h"
#include "runsc/edge_session.hpp"

namespace rose::runsc {
namespace {

std::string RequireAndroidDevice() {
  const char* serial = std::getenv("ROSE_ANDROID_DEVICE");
  if (serial == nullptr || serial[0] == '\0') {
    return "";
  }
  return serial;
}

TEST(AndroidIntegrationTest, InvalidBootstrap) {
  std::string serial = RequireAndroidDevice();
  if (serial.empty()) {
    GTEST_SKIP() << "set ROSE_ANDROID_DEVICE for installed-APK validation";
  }
  adb::ReverseBridge bridge(serial);
  auto cancel = platform::CancelToken::Create();
  std::string err;
  EXPECT_FALSE(bridge.Attach(cancel, "invalid-port", &err));
  EXPECT_NE(err.find("设备接入拒绝:"), std::string::npos) << err;
}

TEST(AndroidIntegrationTest, BindingCallbacks) {
  std::string serial = RequireAndroidDevice();
  if (serial.empty()) {
    GTEST_SKIP() << "set ROSE_ANDROID_DEVICE for installed-APK callback validation";
  }

  std::string err;
  auto prefix_opt = platform::RandomTokenHex(&err);
  ASSERT_TRUE(prefix_opt.has_value()) << err;
  const std::string prefix = *prefix_opt;

  const std::vector<std::string> labels = {"shared1", "shared2",  "reconnect", "dead",
                                           "false",   "security", "null"};

  struct SessionRecord {
    std::unique_ptr<EdgeSession> session;
    std::mutex mu;
    std::string stderr_data;
    std::atomic<int> fgs_starts{0};
  };
  std::map<std::string, std::unique_ptr<SessionRecord>> by_label;
  std::map<std::string, SessionRecord*> by_token;

  for (const auto& label : labels) {
    auto rec = std::make_unique<SessionRecord>();
    rec->session = std::make_unique<EdgeSession>();
    rosetta::runsc::Start start;
    start.mutable_list_containers()->set_format(rosetta::runsc::ListContainers::TEXT);
    rec->session->set_start(start);
    const std::string tok = prefix + "." + label;
    rec->session->set_token(tok);
    rec->session->set_stdin_reader([](void*, size_t, std::string*) -> ssize_t { return 0; });
    rec->session->set_stdout_writer([](const void*, size_t, std::string*) { return true; });
    SessionRecord* raw = rec.get();
    rec->session->set_stderr_writer([raw](const void* buf, size_t len, std::string*) {
      std::lock_guard<std::mutex> lk(raw->mu);
      raw->stderr_data.append(static_cast<const char*>(buf), len);
      return true;
    });
    rec->session->set_start_supervisor(
        [raw](const std::shared_ptr<platform::CancelToken>&, std::string*) {
          raw->fgs_starts.fetch_add(1, std::memory_order_relaxed);
          return true;
        });
    rec->session->MarkAccepted();
    by_token[tok] = raw;
    by_label[label] = std::move(rec);
  }

  grpc::Server server;
  ASSERT_TRUE(server.Start(
      0,
      [&by_token](grpc::AttachStream& stream) {
        const auto& tokens = stream.tokens();
        if (tokens.size() != 1) {
          return grpc::Status::Error(grpc::StatusCode::kUnauthenticated, "unknown fixture token");
        }
        auto it = by_token.find(tokens[0]);
        if (it == by_token.end()) {
          return grpc::Status::Error(grpc::StatusCode::kUnauthenticated, "unknown fixture token");
        }
        return it->second->session->HandleAttach(stream);
      },
      &err))
      << err;

  struct ServerCleanup {
    grpc::Server* srv;
    ~ServerCleanup() {
      srv->Stop();
    }
  } server_cleanup{&server};

  auto cancel = platform::CancelToken::Create();
  adb::ReverseBridge bridge(serial);
  ASSERT_TRUE(bridge.Open(cancel, server.bound_port(), &err)) << err;
  struct BridgeCleanup {
    adb::ReverseBridge* b;
    ~BridgeCleanup() {
      std::string close_err;
      EXPECT_TRUE(b->Close(&close_err)) << close_err;
    }
  } bridge_cleanup{&bridge};

  std::atomic<bool> inst_done{false};
  platform::ProcessResult inst_res;
  std::thread inst_thread([&]() {
    inst_res = platform::RunProcess(
        {"adb", "-s", serial, "shell", "am", "instrument", "-w", "-e", "class",
         "com.github.rosetta.app.RoseBindingTest", "-e", "runsc_port",
         std::to_string(bridge.device_port()), "-e", "runsc_token", prefix,
         "com.github.rosetta.app.test/androidx.test.runner.AndroidJUnitRunner"},
        std::chrono::seconds(90), cancel, /*merge_stderr=*/true);
    inst_done.store(true, std::memory_order_release);
  });

  const auto deadline = std::chrono::steady_clock::now() + std::chrono::seconds(90);
  for (const auto& label : labels) {
    auto* rec = by_label.at(label).get();
    int code = -1;
    bool finished = false;
    while (std::chrono::steady_clock::now() < deadline) {
      if (rec->session->WaitFinished(&code, std::chrono::milliseconds(100))) {
        finished = true;
        break;
      }
      if (inst_done.load(std::memory_order_acquire)) {
        break;
      }
    }
    if (!finished) {
      cancel->Cancel();
      inst_thread.join();
      FAIL() << "session " << label << " did not finish; instrumentation=" << inst_res.stdout_data;
    }
    const int expected = (label == "security" || label == "null") ? 1 : 0;
    std::lock_guard<std::mutex> lk(rec->mu);
    EXPECT_EQ(code, expected) << label << " stderr=" << rec->stderr_data;
    if (expected == 0) {
      EXPECT_TRUE(rec->stderr_data.empty()) << label << " unexpected stderr=" << rec->stderr_data;
    }
  }

  EXPECT_EQ(by_label.at("security")->fgs_starts.load(), 0);
  int false_starts = by_label.at("false")->fgs_starts.load();
  EXPECT_GE(false_starts, 1);
  EXPECT_LE(false_starts, 2);

  std::string touch_out;
  ASSERT_TRUE(bridge.device().Run(cancel,
                                  {"shell", "run-as", "com.github.rosetta.app", "touch",
                                   "cache/runsc-binding-" + prefix + ".done"},
                                  &touch_out, &err))
      << err;

  inst_thread.join();
  EXPECT_TRUE(inst_res.spawn_error.empty()) << inst_res.spawn_error;
  EXPECT_TRUE(inst_res.exited);
  EXPECT_EQ(inst_res.exit_code, 0) << inst_res.stdout_data;
  EXPECT_NE(inst_res.stdout_data.find("OK (1 test)"), std::string::npos) << inst_res.stdout_data;
}

class StartupFixtureStream : public grpc::AttachStream {
 public:
  StartupFixtureStream(grpc::AttachStream* inner, std::atomic<bool>* dropped,
                       std::atomic<int>* commands)
      : inner_(inner), dropped_(dropped), commands_(commands) {}

  const std::vector<std::string>& tokens() const override {
    return inner_->tokens();
  }
  std::shared_ptr<platform::CancelToken> cancel_token() const override {
    return inner_->cancel_token();
  }
  bool Recv(rosetta::runsc::UpFrame* out, std::string* error) override {
    return inner_->Recv(out, error);
  }
  bool Send(const rosetta::runsc::DownFrame& frame, std::string* error) override {
    if (frame.has_supervisor_start_result()) {
      bool expected = false;
      if (dropped_->compare_exchange_strong(expected, true)) {
        if (error != nullptr) {
          *error = "fixture dropped startup ACK";
        }
        return false;
      }
    }
    if (frame.has_start()) {
      commands_->fetch_add(1, std::memory_order_relaxed);
    }
    return inner_->Send(frame, error);
  }

 private:
  grpc::AttachStream* inner_;
  std::atomic<bool>* dropped_;
  std::atomic<int>* commands_;
};

TEST(AndroidIntegrationTest, StartupRetry) {
  std::string serial = RequireAndroidDevice();
  if (serial.empty()) {
    GTEST_SKIP() << "set ROSE_ANDROID_DEVICE for installed-APK startup retry validation";
  }

  auto cancel = platform::CancelToken::Create();
  adb::ReverseBridge bridge(serial);
  std::string ps_out;
  std::string err;
  ASSERT_TRUE(bridge.device().Run(cancel, {"shell", "ps", "-A"}, &ps_out, &err)) << err;
  ASSERT_EQ(ps_out.find("com.github.rosetta.app:worker"), std::string::npos)
      << "active Worker; do not stop the application";

  std::string stop_out;
  ASSERT_TRUE(bridge.device().Run(cancel, {"shell", "am", "force-stop", "com.github.rosetta.app"},
                                  &stop_out, &err))
      << err;

  auto tok_opt = platform::RandomTokenHex(&err);
  ASSERT_TRUE(tok_opt.has_value()) << err;
  const std::string tok = *tok_opt;

  std::mutex io_mu;
  std::string stdout_data;
  std::string stderr_data;
  std::atomic<bool> dropped{false};
  std::atomic<int> attempts{0};
  std::atomic<int> commands{0};
  std::atomic<int> fgs{0};

  EdgeSession session;
  rosetta::runsc::Start start;
  start.mutable_list_containers()->set_format(rosetta::runsc::ListContainers::JSON);
  session.set_start(start);
  session.set_token(tok);
  session.set_stdin_reader([](void*, size_t, std::string*) -> ssize_t { return 0; });
  session.set_stdout_writer([&](const void* buf, size_t len, std::string*) {
    std::lock_guard<std::mutex> lk(io_mu);
    stdout_data.append(static_cast<const char*>(buf), len);
    return true;
  });
  session.set_stderr_writer([&](const void* buf, size_t len, std::string*) {
    std::lock_guard<std::mutex> lk(io_mu);
    stderr_data.append(static_cast<const char*>(buf), len);
    return true;
  });
  session.set_start_supervisor(
      [&](const std::shared_ptr<platform::CancelToken>& c, std::string* e) {
        fgs.fetch_add(1, std::memory_order_relaxed);
        return bridge.device().StartSupervisor(c, e);
      });

  grpc::Server server;
  ASSERT_TRUE(server.Start(
      0,
      [&](grpc::AttachStream& stream) {
        attempts.fetch_add(1, std::memory_order_relaxed);
        StartupFixtureStream wrapped(&stream, &dropped, &commands);
        return session.HandleAttach(wrapped);
      },
      &err))
      << err;
  struct ServerCleanup {
    grpc::Server* srv;
    ~ServerCleanup() {
      srv->Stop();
    }
  } server_cleanup{&server};

  ASSERT_TRUE(bridge.Open(cancel, server.bound_port(), &err)) << err;
  struct BridgeCleanup {
    adb::ReverseBridge* b;
    ~BridgeCleanup() {
      std::string close_err;
      EXPECT_TRUE(b->Close(&close_err)) << close_err;
    }
  } bridge_cleanup{&bridge};

  ASSERT_TRUE(bridge.Attach(cancel, tok, &err)) << err;
  session.MarkAccepted();

  int code = -1;
  ASSERT_TRUE(session.WaitFinished(&code, std::chrono::seconds(90)));
  EXPECT_EQ(code, 0);
  EXPECT_EQ(stdout_data, "[]\n");
  EXPECT_TRUE(stderr_data.empty()) << stderr_data;
  EXPECT_TRUE(dropped.load());
  EXPECT_GE(attempts.load(), 2);
  EXPECT_EQ(commands.load(), 1);
  EXPECT_GE(fgs.load(), 1);
}

}  // namespace
}  // namespace rose::runsc
