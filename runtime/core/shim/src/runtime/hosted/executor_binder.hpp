#pragma once

#include <cstddef>
#include <cstdint>
#include <memory>

#include "rust/cxx.h"

namespace aidl::com::github::rosetta::sys::core {
class IExecutorObserver;
}  // namespace aidl::com::github::rosetta::sys::core

namespace rosetta::core::shim {

struct EndpointState;

// Owns a remote IExecutorObserver proxy for oneway FD pressure snapshots.
class ObserverSender final {
 public:
  explicit ObserverSender(
      std::shared_ptr<::aidl::com::github::rosetta::sys::core::IExecutorObserver> observer) noexcept;
  ~ObserverSender();

  // Returns an empty string on STATUS_OK, or the Binder status description on failure.
  ::rust::String send_snapshot(
      std::int32_t soft_limit, std::int32_t open_count, std::int32_t reserve) const noexcept;

 private:
  std::shared_ptr<::aidl::com::github::rosetta::sys::core::IExecutorObserver> observer_;
};

// Creates a BnExecutor AIBinder owning `state` and returns an AIBinder* with +1 strong ref.
std::size_t create_executor_binder(::rust::Box<EndpointState> state) noexcept;

}  // namespace rosetta::core::shim
