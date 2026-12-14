#include "executor_binder.hpp"

#include <aidl/com/github/rosetta/sys/core/BnExecutor.h>
#include <aidl/com/github/rosetta/sys/core/IExecutorObserver.h>
#include <android/binder_auto_utils.h>
#include <android/binder_ibinder.h>
#include <android/binder_status.h>

#include <cstdint>
#include <memory>
#include <string>
#include <utility>
#include <vector>

#include "binder_cxxbridge.h"

namespace rosetta::core::shim {
namespace {

constexpr int32_t kErrorOutOfSync = 1;
constexpr int32_t kErrorImportFailed = 2;

::ndk::ScopedAStatus to_scoped_status(const BinderOutcome& outcome) noexcept {
  if (outcome.ok) {
    return ::ndk::ScopedAStatus::ok();
  }
  const std::string msg(outcome.message);
  switch (outcome.error_kind) {
    case BinderErrorKind::Security:
      return ::ndk::ScopedAStatus::fromExceptionCodeWithMessage(EX_SECURITY, msg.c_str());
    case BinderErrorKind::IllegalArgument:
      return ::ndk::ScopedAStatus::fromExceptionCodeWithMessage(EX_ILLEGAL_ARGUMENT, msg.c_str());
    case BinderErrorKind::OutOfSync:
      return ::ndk::ScopedAStatus::fromServiceSpecificErrorWithMessage(
          kErrorOutOfSync, msg.c_str());
    case BinderErrorKind::ImportFailed:
      return ::ndk::ScopedAStatus::fromServiceSpecificErrorWithMessage(
          kErrorImportFailed, msg.c_str());
    case BinderErrorKind::IllegalState:
    default:
      return ::ndk::ScopedAStatus::fromExceptionCodeWithMessage(EX_ILLEGAL_STATE, msg.c_str());
  }
}

::rust::Slice<const uint8_t> to_byte_slice(const std::vector<uint8_t>& bytes) noexcept {
  static constexpr uint8_t kEmptyByte = 0;
  const uint8_t* ptr = bytes.empty() ? &kEmptyByte : bytes.data();
  return ::rust::Slice<const uint8_t>(ptr, bytes.size());
}

class RustBnExecutor final : public ::aidl::com::github::rosetta::sys::core::BnExecutor {
 public:
  explicit RustBnExecutor(::rust::Box<EndpointState> state) noexcept
      : state_(std::move(state)) {}

  ::ndk::ScopedAStatus attach(
      const std::vector<uint8_t>& in_config,
      const ::ndk::ScopedFileDescriptor& in_memoryFile,
      const ::ndk::ScopedFileDescriptor& in_kill,
      const std::shared_ptr<::aidl::com::github::rosetta::sys::core::IExecutorObserver>&
          in_observer,
      std::vector<uint8_t>* _aidl_return) override {
    const uint32_t calling_uid = static_cast<uint32_t>(AIBinder_getCallingUid());
    std::unique_ptr<ObserverSender> observer;
    if (in_observer != nullptr) {
      observer = std::make_unique<ObserverSender>(in_observer);
    }
    AttachOutcome out = state_->attach(
        calling_uid,
        to_byte_slice(in_config),
        in_memoryFile.get(),
        in_kill.get(),
        std::move(observer));
    if (out.status.ok && _aidl_return != nullptr) {
      _aidl_return->assign(out.ready.begin(), out.ready.end());
    }
    return to_scoped_status(out.status);
  }

  ::ndk::ScopedAStatus createThread(
      int64_t in_sysmsgId,
      const ::ndk::ScopedFileDescriptor& in_interrupt,
      int32_t* _aidl_return) override {
    const uint32_t calling_uid = static_cast<uint32_t>(AIBinder_getCallingUid());
    CreateThreadOutcome out =
        state_->create_thread(calling_uid, in_sysmsgId, in_interrupt.get());
    if (out.status.ok && _aidl_return != nullptr) {
      *_aidl_return = out.tid;
    }
    return to_scoped_status(out.status);
  }

  ::ndk::ScopedAStatus startThread(int64_t in_sysmsgId) override {
    const uint32_t calling_uid = static_cast<uint32_t>(AIBinder_getCallingUid());
    BinderOutcome out = state_->start_thread(calling_uid, in_sysmsgId);
    return to_scoped_status(out);
  }

  ::ndk::ScopedAStatus filesUpdated(
      const std::vector<uint8_t>& in_update,
      const std::vector<::ndk::ScopedFileDescriptor>& in_fds,
      int64_t* _aidl_return) override {
    const uint32_t calling_uid = static_cast<uint32_t>(AIBinder_getCallingUid());
    static constexpr int32_t kEmptyFd = -1;
    std::vector<int32_t> raw_fds;
    raw_fds.reserve(in_fds.size());
    for (const auto& fd : in_fds) {
      raw_fds.push_back(fd.get());
    }
    const int32_t* fd_ptr = raw_fds.empty() ? &kEmptyFd : raw_fds.data();
    const ::rust::Slice<const int32_t> fds_slice(fd_ptr, raw_fds.size());
    FilesUpdatedOutcome out =
        state_->files_updated(calling_uid, to_byte_slice(in_update), fds_slice);
    if (out.status.ok && _aidl_return != nullptr) {
      *_aidl_return = out.applied_revision;
    }
    return to_scoped_status(out.status);
  }

  ::ndk::ScopedAStatus setProcessName(const std::vector<uint8_t>& in_name) override {
    const uint32_t calling_uid = static_cast<uint32_t>(AIBinder_getCallingUid());
    state_->set_process_name(calling_uid, to_byte_slice(in_name));
    return ::ndk::ScopedAStatus::ok();
  }

 private:
  ::rust::Box<EndpointState> state_;
};

}  // namespace

ObserverSender::ObserverSender(
    std::shared_ptr<::aidl::com::github::rosetta::sys::core::IExecutorObserver> observer) noexcept
    : observer_(std::move(observer)) {}

ObserverSender::~ObserverSender() = default;

::rust::String ObserverSender::send_snapshot(
    std::int32_t soft_limit, std::int32_t open_count, std::int32_t reserve) const noexcept {
  if (observer_ == nullptr) {
    return ::rust::String("null IExecutorObserver");
  }
  ::ndk::ScopedAStatus status = observer_->onFdSnapshot(soft_limit, open_count, reserve);
  if (status.isOk()) {
    return ::rust::String();
  }
  return ::rust::String(status.getDescription());
}

std::size_t create_executor_binder(::rust::Box<EndpointState> state) noexcept {
  auto service = ::ndk::SharedRefBase::make<RustBnExecutor>(std::move(state));
  ::ndk::SpAIBinder binder = service->asBinder();
  AIBinder* raw = binder.get();
  if (raw == nullptr) {
    return 0;
  }
  // Retain +1 strong reference for the caller before SpAIBinder drops its scope reference.
  AIBinder_incStrong(raw);
  return reinterpret_cast<std::size_t>(raw);
}

}  // namespace rosetta::core::shim
