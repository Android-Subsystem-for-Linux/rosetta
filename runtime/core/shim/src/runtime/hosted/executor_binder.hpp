#pragma once

#include <cstddef>

#include "rust/cxx.h"

namespace rosetta::core::shim {

struct EndpointState;

// Creates a BnExecutor AIBinder owning `state` and returns an AIBinder* with +1 strong ref.
std::size_t create_executor_binder(::rust::Box<EndpointState> state) noexcept;

}  // namespace rosetta::core::shim
