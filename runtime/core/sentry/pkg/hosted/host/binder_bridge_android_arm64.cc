#if defined(__ANDROID__) && defined(__aarch64__)

#include <aidl/com/github/rosetta/sys/core/IExecutor.h>
#include <android/binder_auto_utils.h>

#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <string>
#include <utility>
#include <vector>

namespace {

using ::aidl::com::github::rosetta::sys::core::IExecutor;

// Wraps a caller-owned file descriptor in ScopedFileDescriptor for the duration
// of a synchronous Binder call without transferring close ownership to C++.
class BorrowedScopedFd {
 public:
  explicit BorrowedScopedFd(int fd) : fd_(fd) {}
  ~BorrowedScopedFd() { (void)fd_.release(); }

  BorrowedScopedFd(const BorrowedScopedFd&) = delete;
  BorrowedScopedFd& operator=(const BorrowedScopedFd&) = delete;

  const ::ndk::ScopedFileDescriptor& get() const { return fd_; }

 private:
  ::ndk::ScopedFileDescriptor fd_;
};

void set_error(char* err_buf, size_t err_cap, const char* msg) {
  if (err_buf == nullptr || err_cap == 0) {
    return;
  }
  std::snprintf(err_buf, err_cap, "%s", msg != nullptr ? msg : "unknown binder error");
}

void set_status_error(const ::ndk::ScopedAStatus& status, char* err_buf, size_t err_cap) {
  const std::string desc = status.getDescription();
  set_error(err_buf, err_cap, desc.c_str());
}

IExecutor* unwrap_client(uintptr_t client, char* err_buf, size_t err_cap) {
  auto* holder = reinterpret_cast<std::shared_ptr<IExecutor>*>(client);
  if (holder == nullptr || *holder == nullptr) {
    set_error(err_buf, err_cap, "executor binder is closed");
    return nullptr;
  }
  return holder->get();
}

}  // namespace

extern "C" {

int rosetta_binder_open(
    uintptr_t raw_binder, uintptr_t* out_client, char* err_buf, size_t err_cap) {
  *out_client = 0;
  if (raw_binder == 0) {
    set_error(err_buf, err_cap, "null executor AIBinder");
    return -1;
  }
  // SpAIBinder adopts the +1 strong reference produced by AIBinder_fromJavaBinder via JNA.
  ::ndk::SpAIBinder binder(reinterpret_cast<AIBinder*>(raw_binder));
  std::shared_ptr<IExecutor> proxy = IExecutor::fromBinder(binder);
  if (proxy == nullptr) {
    set_error(err_buf, err_cap, "IExecutor::fromBinder failed (interface descriptor mismatch)");
    return -1;
  }
  auto* holder = new std::shared_ptr<IExecutor>(std::move(proxy));
  *out_client = reinterpret_cast<uintptr_t>(holder);
  return 0;
}

int rosetta_binder_attach(
    uintptr_t client,
    const uint8_t* config,
    int32_t config_len,
    int memory_fd,
    int control_fd,
    int kill_fd,
    uint8_t** out_ready,
    int32_t* out_ready_len,
    char* err_buf,
    size_t err_cap) {
  *out_ready = nullptr;
  *out_ready_len = 0;
  if (config_len < 0) {
    set_error(err_buf, err_cap, "negative executor bootstrap length");
    return -1;
  }
  IExecutor* proxy = unwrap_client(client, err_buf, err_cap);
  if (proxy == nullptr) {
    return -1;
  }

  std::vector<uint8_t> config_vec;
  if (config != nullptr && config_len > 0) {
    config_vec.assign(config, config + config_len);
  }
  BorrowedScopedFd memory(memory_fd);
  BorrowedScopedFd control(control_fd);
  BorrowedScopedFd kill(kill_fd);
  std::vector<uint8_t> ready_vec;

  ::ndk::ScopedAStatus status =
      proxy->attach(config_vec, memory.get(), control.get(), kill.get(), &ready_vec);
  if (!status.isOk()) {
    set_status_error(status, err_buf, err_cap);
    return -1;
  }
  if (!ready_vec.empty()) {
    if (ready_vec.size() > static_cast<size_t>(INT32_MAX)) {
      set_error(err_buf, err_cap, "executor ready payload exceeds int32 limit");
      return -1;
    }
    auto* buf = static_cast<uint8_t*>(std::malloc(ready_vec.size()));
    if (buf == nullptr) {
      set_error(err_buf, err_cap, "out of memory allocating executor ready buffer");
      return -1;
    }
    std::memcpy(buf, ready_vec.data(), ready_vec.size());
    *out_ready = buf;
    *out_ready_len = static_cast<int32_t>(ready_vec.size());
  }
  return 0;
}

int rosetta_binder_create_thread(
    uintptr_t client,
    uint32_t sysmsg_id,
    int interrupt_fd,
    int32_t* out_tid,
    char* err_buf,
    size_t err_cap) {
  *out_tid = 0;
  IExecutor* proxy = unwrap_client(client, err_buf, err_cap);
  if (proxy == nullptr) {
    return -1;
  }
  BorrowedScopedFd interrupt(interrupt_fd);
  int32_t tid = 0;
  ::ndk::ScopedAStatus status =
      proxy->createThread(static_cast<int64_t>(sysmsg_id), interrupt.get(), &tid);
  if (!status.isOk()) {
    set_status_error(status, err_buf, err_cap);
    return -1;
  }
  *out_tid = tid;
  return 0;
}

int rosetta_binder_start_thread(
    uintptr_t client,
    uint32_t sysmsg_id,
    char* err_buf,
    size_t err_cap) {
  IExecutor* proxy = unwrap_client(client, err_buf, err_cap);
  if (proxy == nullptr) {
    return -1;
  }
  ::ndk::ScopedAStatus status = proxy->startThread(static_cast<int64_t>(sysmsg_id));
  if (!status.isOk()) {
    set_status_error(status, err_buf, err_cap);
    return -1;
  }
  return 0;
}

void rosetta_binder_close(uintptr_t client) {
  auto* holder = reinterpret_cast<std::shared_ptr<IExecutor>*>(client);
  delete holder;
}

}  // extern "C"

#endif
