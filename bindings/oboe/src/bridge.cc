#include "bridge.hpp"

#include <cstddef>
#include <cstdint>
#include <memory>
#include <string>
#include <utility>

#include "oboe/Oboe.h"
#include "oboe_cxxbridge.h"

namespace asl::oboe {
namespace {

::rust::String format_result(::oboe::Result result) noexcept {
  const char* text = ::oboe::convertToText(result);
  std::string message = text != nullptr ? text : "Oboe error";
  message.append(" (");
  message.append(std::to_string(static_cast<int32_t>(result)));
  message.push_back(')');
  return ::rust::String(message);
}

class CallbackAdapter final : public ::oboe::AudioStreamDataCallback,
                              public ::oboe::AudioStreamErrorCallback {
 public:
  CallbackAdapter(SampleFormat format, ::rust::Box<OutputCallback> callback) noexcept
      : format_(format), callback_(std::move(callback)) {}

  ::oboe::DataCallbackResult onAudioReady(::oboe::AudioStream* stream, void* audio_data,
                                          int32_t num_frames) override {
    const int32_t channels = stream != nullptr ? stream->getChannelCount() : 0;
    const size_t sample_count =
        num_frames > 0 && channels > 0 && audio_data != nullptr
            ? static_cast<size_t>(num_frames) * static_cast<size_t>(channels)
            : 0;
    bool cont = false;
    if (format_ == SampleFormat::Float) {
      float empty = 0.0f;
      auto* ptr = sample_count > 0 ? static_cast<float*>(audio_data) : &empty;
      cont = callback_->on_audio_ready_f32(::rust::Slice<float>(ptr, sample_count), channels);
    } else {
      int16_t empty = 0;
      auto* ptr = sample_count > 0 ? static_cast<int16_t*>(audio_data) : &empty;
      cont = callback_->on_audio_ready_i16(::rust::Slice<int16_t>(ptr, sample_count), channels);
    }
    return cont ? ::oboe::DataCallbackResult::Continue : ::oboe::DataCallbackResult::Stop;
  }

  void onErrorAfterClose(::oboe::AudioStream* /*stream*/, ::oboe::Result error) override {
    callback_->on_error_after_close(static_cast<int32_t>(error));
  }

 private:
  SampleFormat format_;
  ::rust::Box<OutputCallback> callback_;
};

class InputCallbackAdapter final : public ::oboe::AudioStreamDataCallback,
                                   public ::oboe::AudioStreamErrorCallback {
 public:
  InputCallbackAdapter(SampleFormat format, ::rust::Box<InputCallback> callback) noexcept
      : format_(format), callback_(std::move(callback)) {}

  ::oboe::DataCallbackResult onAudioReady(::oboe::AudioStream* stream, void* audio_data,
                                          int32_t num_frames) override {
    const int32_t channels = stream != nullptr ? stream->getChannelCount() : 1;
    const size_t sample_count =
        num_frames > 0 && channels > 0 && audio_data != nullptr
            ? static_cast<size_t>(num_frames) * static_cast<size_t>(channels)
            : 0;
    bool cont = false;
    if (format_ == SampleFormat::Float) {
      const float empty = 0.0f;
      const auto* ptr = sample_count > 0 ? static_cast<const float*>(audio_data) : &empty;
      cont = callback_->on_audio_ready_f32(::rust::Slice<const float>(ptr, sample_count), channels);
    } else {
      const int16_t empty = 0;
      const auto* ptr = sample_count > 0 ? static_cast<const int16_t*>(audio_data) : &empty;
      cont =
          callback_->on_audio_ready_i16(::rust::Slice<const int16_t>(ptr, sample_count), channels);
    }
    return cont ? ::oboe::DataCallbackResult::Continue : ::oboe::DataCallbackResult::Stop;
  }

  void onErrorAfterClose(::oboe::AudioStream* /*stream*/, ::oboe::Result error) override {
    callback_->on_error_after_close(static_cast<int32_t>(error));
  }

 private:
  SampleFormat format_;
  ::rust::Box<InputCallback> callback_;
};

}  // namespace

OboeStream::OboeStream(std::shared_ptr<::oboe::AudioStream> inner) noexcept
    : inner_(std::move(inner)) {}

OboeStream::~OboeStream() noexcept {
  if (inner_ != nullptr) {
    (void)inner_->close();
  }
}

StatusOutcome OboeStream::start() noexcept {
  const ::oboe::Result result = inner_->start();
  if (result == ::oboe::Result::OK) {
    return StatusOutcome{true, ::rust::String()};
  }
  return StatusOutcome{false, format_result(result)};
}

void OboeStream::set_performance_hint_enabled(bool enabled) noexcept {
  inner_->setPerformanceHintEnabled(enabled);
}

bool OboeStream::is_performance_hint_enabled() const noexcept {
  return inner_->isPerformanceHintEnabled();
}

bool OboeStream::is_exclusive() const noexcept {
  return inner_->getSharingMode() == ::oboe::SharingMode::Exclusive;
}

bool OboeStream::is_mmap_used() noexcept {
  return inner_->isMMapUsed();
}

int32_t OboeStream::get_device_id() const noexcept {
  return inner_->getDeviceId();
}

HardwareFormat OboeStream::get_hardware_format() const noexcept {
  switch (inner_->getHardwareFormat()) {
    case ::oboe::AudioFormat::Unspecified:
      return HardwareFormat::Unspecified;
    case ::oboe::AudioFormat::I16:
      return HardwareFormat::I16;
    case ::oboe::AudioFormat::Float:
      return HardwareFormat::Float;
    default:
      return HardwareFormat::Other;
  }
}

int32_t OboeStream::get_channel_count() const noexcept {
  return inner_->getChannelCount();
}

int32_t OboeStream::get_sample_rate() const noexcept {
  return inner_->getSampleRate();
}

int32_t OboeStream::get_device_sample_rate() const noexcept {
  return inner_->getDeviceSampleRate();
}

int32_t OboeStream::get_frames_per_burst() noexcept {
  return inner_->getFramesPerBurst();
}

int32_t OboeStream::get_buffer_size_in_frames() const noexcept {
  return inner_->getBufferSizeInFrames();
}

int32_t OboeStream::get_buffer_capacity_in_frames() const noexcept {
  return inner_->getBufferCapacityInFrames();
}

ValueI32Outcome OboeStream::set_buffer_size_in_frames(int32_t requested_frames) noexcept {
  const auto result = inner_->setBufferSizeInFrames(requested_frames);
  if (!result) {
    return ValueI32Outcome{false, 0};
  }
  return ValueI32Outcome{true, result.value()};
}

bool OboeStream::is_xrun_count_supported() const noexcept {
  return inner_->isXRunCountSupported();
}

ValueI32Outcome OboeStream::get_xrun_count() noexcept {
  const auto result = inner_->getXRunCount();
  if (!result) {
    return ValueI32Outcome{false, 0};
  }
  return ValueI32Outcome{true, result.value()};
}

ValueF64Outcome OboeStream::calculate_latency_millis() noexcept {
  const auto result = inner_->calculateLatencyMillis();
  if (!result) {
    return ValueF64Outcome{false, 0.0};
  }
  return ValueF64Outcome{true, result.value()};
}

int32_t error_disconnected_code() noexcept {
  return static_cast<int32_t>(::oboe::Result::ErrorDisconnected);
}

OpenOutcome open_output_stream(int32_t sample_rate, SampleFormat format, bool prefer_exclusive,
                               ::rust::Box<OutputCallback> callback) noexcept {
  auto adapter = std::make_shared<CallbackAdapter>(format, std::move(callback));

  ::oboe::AudioStreamBuilder builder;
  builder.setDirection(::oboe::Direction::Output)
      ->setChannelCount(::oboe::ChannelCount::Stereo)
      ->setChannelConversionAllowed(true)
      ->setFormat(format == SampleFormat::Float ? ::oboe::AudioFormat::Float
                                                : ::oboe::AudioFormat::I16)
      ->setSampleRate(sample_rate)
      ->setUsage(::oboe::Usage::Media)
      ->setContentType(::oboe::ContentType::Music)
      ->setSharingMode(prefer_exclusive ? ::oboe::SharingMode::Exclusive
                                        : ::oboe::SharingMode::Shared)
      ->setPerformanceMode(::oboe::PerformanceMode::LowLatency)
      ->setSampleRateConversionQuality(::oboe::SampleRateConversionQuality::Medium)
      ->setDataCallback(adapter)
      ->setErrorCallback(adapter);

  std::shared_ptr<::oboe::AudioStream> stream;
  const ::oboe::Result result = builder.openStream(stream);
  if (result != ::oboe::Result::OK || stream == nullptr) {
    return OpenOutcome{false, format_result(result), nullptr};
  }
  return OpenOutcome{true, ::rust::String(), std::make_unique<OboeStream>(std::move(stream))};
}

OpenOutcome open_input_stream(int32_t sample_rate, SampleFormat format,
                              ::rust::Box<InputCallback> callback) noexcept {
  auto adapter = std::make_shared<InputCallbackAdapter>(format, std::move(callback));

  ::oboe::AudioStreamBuilder builder;
  builder.setDirection(::oboe::Direction::Input)
      ->setSharingMode(::oboe::SharingMode::Shared)
      ->setInputPreset(::oboe::InputPreset::VoiceRecognition)
      ->setPerformanceMode(::oboe::PerformanceMode::LowLatency)
      ->setChannelCount(::oboe::ChannelCount::Mono)
      ->setChannelConversionAllowed(true)
      ->setSampleRateConversionQuality(::oboe::SampleRateConversionQuality::Medium)
      ->setSampleRate(sample_rate)
      ->setFormat(format == SampleFormat::Float ? ::oboe::AudioFormat::Float
                                                : ::oboe::AudioFormat::I16)
      ->setDataCallback(adapter)
      ->setErrorCallback(adapter);

  std::shared_ptr<::oboe::AudioStream> stream;
  const ::oboe::Result result = builder.openStream(stream);
  if (result != ::oboe::Result::OK || stream == nullptr) {
    return OpenOutcome{false, format_result(result), nullptr};
  }
  return OpenOutcome{true, ::rust::String(), std::make_unique<OboeStream>(std::move(stream))};
}

}  // namespace asl::oboe
