#if defined(__ANDROID__) && defined(__aarch64__)

#include <aidl/com/github/rosetta/sys/core/BnExecutorObserver.h>
#include <aidl/com/github/rosetta/sys/core/IExecutor.h>
#include <android/binder_auto_utils.h>
#include <android/binder_ibinder.h>
#include <fcntl.h>
#include <unistd.h>

#include <cerrno>
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <mutex>
#include <string>
#include <unordered_map>
#include <utility>
#include <vector>

namespace {

using ::aidl::com::github::rosetta::sys::core::BnExecutorObserver;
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

// Borrows a slice of caller-owned FDs for a synchronous Binder transaction
// without duplicating or closing them on return.
class BorrowedScopedFdVector {
 public:
  BorrowedScopedFdVector(const int* fds, int32_t count) {
    if (fds != nullptr && count > 0) {
      vec_.reserve(static_cast<size_t>(count));
      for (int32_t i = 0; i < count; ++i) {
        vec_.emplace_back(fds[i]);
      }
    }
  }
  ~BorrowedScopedFdVector() {
    for (auto& fd : vec_) {
      (void)fd.release();
    }
  }

  BorrowedScopedFdVector(const BorrowedScopedFdVector&) = delete;
  BorrowedScopedFdVector& operator=(const BorrowedScopedFdVector&) = delete;

  const std::vector<::ndk::ScopedFileDescriptor>& get() const { return vec_; }

 private:
  std::vector<::ndk::ScopedFileDescriptor> vec_;
};

struct ClientMailbox {
  int wake_fd = -1;
  std::mutex mu;
  bool closed = false;
  bool dead = false;
  bool has_snapshot = false;
  uint32_t soft_limit = 0;
  uint32_t open_count = 0;
  uint32_t reserve = 0;

  explicit ClientMailbox(int dup_wake_fd) noexcept : wake_fd(dup_wake_fd) {}

  ~ClientMailbox() {
    if (wake_fd >= 0) {
      ::close(wake_fd);
    }
  }

  void wake_locked() const noexcept {
    if (wake_fd < 0) {
      return;
    }
    const uint64_t one = 1;
    ssize_t rc;
    do {
      rc = ::write(wake_fd, &one, sizeof(one));
    } while (rc < 0 && errno == EINTR);
  }
};

// API 29 lacks AIBinder_DeathRecipient_setOnUnlinked (introduced in API 33),
// so cookies cannot safely carry raw heap pointers. A monotonic integer token
// table ensures concurrent death callbacks after unlink/close never UAF.
class DeathRegistry {
 public:
  static DeathRegistry& instance() {
    static auto* registry = new DeathRegistry();
    return *registry;
  }

  AIBinder_DeathRecipient* recipient() const noexcept { return recipient_; }

  uint64_t register_slot(const std::shared_ptr<ClientMailbox>& mailbox) {
    std::lock_guard<std::mutex> lock(mu_);
    const uint64_t token = ++next_token_;
    slots_.emplace(token, mailbox);
    return token;
  }

  void unregister_slot(uint64_t token) {
    std::lock_guard<std::mutex> lock(mu_);
    slots_.erase(token);
  }

 private:
  DeathRegistry()
      : recipient_(AIBinder_DeathRecipient_new(&DeathRegistry::on_binder_died)) {}

  static void on_binder_died(void* cookie) {
    const uint64_t token = static_cast<uint64_t>(reinterpret_cast<uintptr_t>(cookie));
    std::shared_ptr<ClientMailbox> mailbox;
    {
      auto& reg = instance();
      std::lock_guard<std::mutex> lock(reg.mu_);
      auto it = reg.slots_.find(token);
      if (it != reg.slots_.end()) {
        mailbox = it->second.lock();
        reg.slots_.erase(it);
      }
    }
    if (mailbox == nullptr) {
      return;
    }
    std::lock_guard<std::mutex> lock(mailbox->mu);
    if (!mailbox->closed && !mailbox->dead) {
      mailbox->dead = true;
      mailbox->wake_locked();
    }
  }

  AIBinder_DeathRecipient* recipient_;
  std::mutex mu_;
  uint64_t next_token_ = 0;
  std::unordered_map<uint64_t, std::weak_ptr<ClientMailbox>> slots_;
};

class GoBnExecutorObserver final : public BnExecutorObserver {
 public:
  GoBnExecutorObserver(std::weak_ptr<ClientMailbox> mailbox, uid_t expected_uid) noexcept
      : mailbox_(std::move(mailbox)), expected_uid_(expected_uid) {}

  ::ndk::ScopedAStatus onFdSnapshot(
      int32_t in_softLimit, int32_t in_openCount, int32_t in_reserve) override {
    if (AIBinder_getCallingUid() != expected_uid_) {
      return ::ndk::ScopedAStatus::ok();
    }
    std::shared_ptr<ClientMailbox> mailbox = mailbox_.lock();
    if (mailbox == nullptr) {
      return ::ndk::ScopedAStatus::ok();
    }
    std::lock_guard<std::mutex> lock(mailbox->mu);
    if (mailbox->closed || mailbox->dead) {
      return ::ndk::ScopedAStatus::ok();
    }
    if (in_softLimit < 0 || in_openCount < 0 || in_reserve <= 0) {
      mailbox->dead = true;
      mailbox->wake_locked();
      return ::ndk::ScopedAStatus::ok();
    }
    mailbox->soft_limit = static_cast<uint32_t>(in_softLimit);
    mailbox->open_count = static_cast<uint32_t>(in_openCount);
    mailbox->reserve = static_cast<uint32_t>(in_reserve);
    mailbox->has_snapshot = true;
    mailbox->wake_locked();
    return ::ndk::ScopedAStatus::ok();
  }

 private:
  std::weak_ptr<ClientMailbox> mailbox_;
  uid_t expected_uid_;
};

struct ClientHolder {
  std::shared_ptr<IExecutor> proxy;
  ::ndk::SpAIBinder binder;
  std::shared_ptr<ClientMailbox> mailbox;
  std::shared_ptr<GoBnExecutorObserver> observer;
  uint64_t death_token = 0;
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

ClientHolder* unwrap_holder(uintptr_t client, char* err_buf, size_t err_cap) {
  auto* holder = reinterpret_cast<ClientHolder*>(client);
  if (holder == nullptr || holder->proxy == nullptr) {
    set_error(err_buf, err_cap, "executor binder is closed");
    return nullptr;
  }
  return holder;
}

}  // namespace

extern "C" {

int rosetta_binder_open(
    uintptr_t raw_binder,
    uint32_t self_uid,
    int wake_eventfd,
    uintptr_t* out_client,
    char* err_buf,
    size_t err_cap) {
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
  const int dup_wake_fd = ::fcntl(wake_eventfd, F_DUPFD_CLOEXEC, 0);
  if (dup_wake_fd < 0) {
    set_error(err_buf, err_cap, "dup wake eventfd failed");
    return -1;
  }
  auto mailbox = std::make_shared<ClientMailbox>(dup_wake_fd);
  auto observer = ::ndk::SharedRefBase::make<GoBnExecutorObserver>(
      mailbox, static_cast<uid_t>(self_uid));

  auto& reg = DeathRegistry::instance();
  const uint64_t token = reg.register_slot(mailbox);
  const binder_status_t link_rc = AIBinder_linkToDeath(
      binder.get(), reg.recipient(), reinterpret_cast<void*>(static_cast<uintptr_t>(token)));
  if (link_rc != STATUS_OK) {
    reg.unregister_slot(token);
    if (link_rc == STATUS_DEAD_OBJECT) {
      std::lock_guard<std::mutex> lock(mailbox->mu);
      mailbox->dead = true;
      mailbox->wake_locked();
    } else if (link_rc != STATUS_INVALID_OPERATION) {
      // STATUS_INVALID_OPERATION only occurs for in-process local binders;
      // any other failure prevents death detection and must reject the open.
      set_error(err_buf, err_cap, "AIBinder_linkToDeath failed");
      return -1;
    }
  }

  auto* holder = new ClientHolder{
      std::move(proxy),
      std::move(binder),
      std::move(mailbox),
      std::move(observer),
      link_rc == STATUS_OK ? token : 0,
  };
  *out_client = reinterpret_cast<uintptr_t>(holder);
  return 0;
}

int rosetta_binder_attach(
    uintptr_t client,
    const uint8_t* config,
    int32_t config_len,
    int memory_fd,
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
  ClientHolder* holder = unwrap_holder(client, err_buf, err_cap);
  if (holder == nullptr) {
    return -1;
  }

  std::vector<uint8_t> config_vec;
  if (config != nullptr && config_len > 0) {
    config_vec.assign(config, config + config_len);
  }
  BorrowedScopedFd memory(memory_fd);
  BorrowedScopedFd kill(kill_fd);
  std::vector<uint8_t> ready_vec;

  ::ndk::ScopedAStatus status = holder->proxy->attach(
      config_vec, memory.get(), kill.get(), holder->observer, &ready_vec);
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
  ClientHolder* holder = unwrap_holder(client, err_buf, err_cap);
  if (holder == nullptr) {
    return -1;
  }
  BorrowedScopedFd interrupt(interrupt_fd);
  int32_t tid = 0;
  ::ndk::ScopedAStatus status =
      holder->proxy->createThread(static_cast<int64_t>(sysmsg_id), interrupt.get(), &tid);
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
  ClientHolder* holder = unwrap_holder(client, err_buf, err_cap);
  if (holder == nullptr) {
    return -1;
  }
  ::ndk::ScopedAStatus status = holder->proxy->startThread(static_cast<int64_t>(sysmsg_id));
  if (!status.isOk()) {
    set_status_error(status, err_buf, err_cap);
    return -1;
  }
  return 0;
}

int rosetta_binder_files_updated(
    uintptr_t client,
    const uint8_t* update,
    int32_t update_len,
    const int* fds,
    int32_t fds_len,
    uint64_t* out_applied,
    char* err_buf,
    size_t err_cap) {
  *out_applied = 0;
  if (update_len < 0 || fds_len < 0) {
    set_error(err_buf, err_cap, "negative filesUpdated payload length");
    return -1;
  }
  ClientHolder* holder = unwrap_holder(client, err_buf, err_cap);
  if (holder == nullptr) {
    return -1;
  }
  std::vector<uint8_t> update_vec;
  if (update != nullptr && update_len > 0) {
    update_vec.assign(update, update + update_len);
  }
  BorrowedScopedFdVector borrowed_fds(fds, fds_len);
  int64_t applied = 0;
  ::ndk::ScopedAStatus status =
      holder->proxy->filesUpdated(update_vec, borrowed_fds.get(), &applied);
  if (!status.isOk()) {
    set_status_error(status, err_buf, err_cap);
    return -1;
  }
  if (applied < 0) {
    set_error(err_buf, err_cap, "negative applied_revision from executor");
    return -1;
  }
  *out_applied = static_cast<uint64_t>(applied);
  return 0;
}

int rosetta_binder_set_process_name(
    uintptr_t client,
    const uint8_t* name,
    int32_t name_len,
    char* err_buf,
    size_t err_cap) {
  if (name_len < 0) {
    set_error(err_buf, err_cap, "negative process name length");
    return -1;
  }
  ClientHolder* holder = unwrap_holder(client, err_buf, err_cap);
  if (holder == nullptr) {
    return -1;
  }
  std::vector<uint8_t> name_vec;
  if (name != nullptr && name_len > 0) {
    name_vec.assign(name, name + name_len);
  }
  ::ndk::ScopedAStatus status = holder->proxy->setProcessName(name_vec);
  if (!status.isOk()) {
    set_status_error(status, err_buf, err_cap);
    return -1;
  }
  return 0;
}

void rosetta_binder_poll(
    uintptr_t client,
    int* out_has_snapshot,
    uint32_t* out_soft_limit,
    uint32_t* out_open_count,
    uint32_t* out_reserve,
    int* out_dead) {
  *out_has_snapshot = 0;
  *out_soft_limit = 0;
  *out_open_count = 0;
  *out_reserve = 0;
  *out_dead = 1;
  auto* holder = reinterpret_cast<ClientHolder*>(client);
  if (holder == nullptr || holder->mailbox == nullptr) {
    return;
  }
  std::lock_guard<std::mutex> lock(holder->mailbox->mu);
  if (holder->mailbox->has_snapshot) {
    *out_has_snapshot = 1;
    *out_soft_limit = holder->mailbox->soft_limit;
    *out_open_count = holder->mailbox->open_count;
    *out_reserve = holder->mailbox->reserve;
    holder->mailbox->has_snapshot = false;
  }
  *out_dead = (holder->mailbox->dead || holder->mailbox->closed) ? 1 : 0;
}

void rosetta_binder_close(uintptr_t client) {
  auto* holder = reinterpret_cast<ClientHolder*>(client);
  if (holder == nullptr) {
    return;
  }
  if (holder->death_token != 0) {
    auto& reg = DeathRegistry::instance();
    reg.unregister_slot(holder->death_token);
    if (holder->binder.get() != nullptr) {
      (void)AIBinder_unlinkToDeath(
          holder->binder.get(),
          reg.recipient(),
          reinterpret_cast<void*>(static_cast<uintptr_t>(holder->death_token)));
    }
  }
  if (holder->mailbox != nullptr) {
    std::lock_guard<std::mutex> lock(holder->mailbox->mu);
    holder->mailbox->closed = true;
    holder->mailbox->wake_locked();
  }
  delete holder;
}

}  // extern "C"

#endif
