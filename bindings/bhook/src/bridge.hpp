#pragma once

#include <cstdint>
#include <memory>
#include <string>
#include <vector>

#include "rust/cxx.h"

namespace asl::bhook {

enum class ActionKind : uint8_t;
struct OpenOutcome;
struct StatOutcome;
struct AccessOutcome;
struct InstallOutcome;

class HookSet final {
 public:
  HookSet(std::unique_ptr<std::vector<std::string>> caller_prefixes,
          std::vector<void*> stubs) noexcept;
  ~HookSet() noexcept;

  HookSet(const HookSet&) = delete;
  HookSet& operator=(const HookSet&) = delete;

 private:
  // `stubs_` must be unhooked in `~HookSet()` before `caller_prefixes_` is freed because
  // ByteHook retains `caller_prefixes_.get()` as the allow-filter arg until `bytehook_unhook`.
  std::unique_ptr<std::vector<std::string>> caller_prefixes_;
  std::vector<void*> stubs_;
};

InstallOutcome install_partial_posix_io_hooks(
    ::rust::Slice<const ::rust::Str> caller_prefixes) noexcept;

}  // namespace asl::bhook
