#pragma once

#include <cstdint>
#include <memory>

#include "rust/cxx.h"

namespace oboe {
class AudioStream;
}  // namespace oboe

namespace asl::oboe {

enum class SampleFormat : uint8_t;
enum class HardwareFormat : uint8_t;
struct OpenOutcome;
struct ValueI32Outcome;
struct ValueF64Outcome;
struct StatusOutcome;
struct OutputCallback;
struct InputCallback;

class OboeStream final {
 public:
  explicit OboeStream(std::shared_ptr<::oboe::AudioStream> inner) noexcept;
  ~OboeStream() noexcept;

  OboeStream(const OboeStream&) = delete;
  OboeStream& operator=(const OboeStream&) = delete;

  StatusOutcome start() noexcept;
  void set_performance_hint_enabled(bool enabled) noexcept;
  bool is_performance_hint_enabled() const noexcept;
  bool is_exclusive() const noexcept;
  bool is_mmap_used() noexcept;
  int32_t get_device_id() const noexcept;
  HardwareFormat get_hardware_format() const noexcept;
  int32_t get_channel_count() const noexcept;
  int32_t get_sample_rate() const noexcept;
  int32_t get_device_sample_rate() const noexcept;
  int32_t get_frames_per_burst() noexcept;
  int32_t get_buffer_size_in_frames() const noexcept;
  int32_t get_buffer_capacity_in_frames() const noexcept;
  ValueI32Outcome set_buffer_size_in_frames(int32_t requested_frames) noexcept;
  bool is_xrun_count_supported() const noexcept;
  ValueI32Outcome get_xrun_count() noexcept;
  ValueF64Outcome calculate_latency_millis() noexcept;

 private:
  std::shared_ptr<::oboe::AudioStream> inner_;
};

int32_t error_disconnected_code() noexcept;
OpenOutcome open_output_stream(int32_t sample_rate, SampleFormat format, bool prefer_exclusive,
                               ::rust::Box<OutputCallback> callback) noexcept;
OpenOutcome open_input_stream(int32_t sample_rate, SampleFormat format,
                              ::rust::Box<InputCallback> callback) noexcept;

}  // namespace asl::oboe
