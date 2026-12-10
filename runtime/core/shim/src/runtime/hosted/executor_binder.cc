#include "executor_binder.hpp"

#include <aidl/com/github/rosetta/sys/core/BnExecutor.h>
#include <android/binder_auto_utils.h>
#include <android/binder_ibinder.h>
#include <android/binder_status.h>

#include <cstdint>
#include <string>
#include <utility>
#include <vector>

#include "binder_cxxbridge.h"

namespace rosetta::core::shim {
namespace {

::ndk::ScopedAStatus to_scoped_status(const BinderOutcome& outcome) noexcept {
  if (outcome.ok) {
    return ::ndk::ScopedAStatus::ok();
  }
  binder_exception_t code = EX_ILLEGAL_STATE;
  switch (outcome.error_kind) {
    case BinderErrorKind::Security:
      code = EX_SECURITY;
      break;
    case BinderErrorKind::IllegalArgument:
      code = EX_ILLEGAL_ARGUMENT;
      break;
    case BinderErrorKind::IllegalState:
    default:
      code = EX_ILLEGAL_STATE;
      break;
  }
  const std::string msg(outcome.message);
  return ::ndk::ScopedAStatus::fromExceptionCodeWithMessage(code, msg.c_str());
}

class RustBnExecutor final : public ::aidl::com::github::rosetta::sys::core::BnExecutor {
 public:
  explicit RustBnExecutor(::rust::Box<EndpointState> state) noexcept
      : state_(std::move(state)) {}

  ::ndk::ScopedAStatus attach(
      const std::vector<uint8_t>& in_config,
      const ::ndk::ScopedFileDescriptor& in_memoryFile,
      const ::ndk::ScopedFileDescriptor& in_control,
      const ::ndk::ScopedFileDescriptor& in_kill,
      std::vector<uint8_t>* _aidl_return) override {
    static constexpr uint8_t kEmptyByte = 0;
    const uint8_t* cfg_ptr = in_config.empty() ? &kEmptyByte : in_config.data();
    const ::rust::Slice<const uint8_t> config_slice(cfg_ptr, in_config.size());
    const uint32_t calling_uid = static_cast<uint32_t>(AIBinder_getCallingUid());
    AttachOutcome out = state_->attach(
        calling_uid,
        config_slice,
        in_memoryFile.get(),
        in_control.get(),
        in_kill.get());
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

 private:
  ::rust::Box<EndpointState> state_;
};

}  // namespace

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
