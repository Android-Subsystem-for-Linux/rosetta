#pragma once

#include <cstdint>
#include <memory>
#include <string>
#include <vector>

#include "platform/cancel.hpp"

namespace rose::adb {

class Device {
 public:
  explicit Device(std::string serial = "") : serial_(std::move(serial)) {}

  const std::string& serial() const {
    return serial_;
  }
  void set_serial(std::string serial) {
    serial_ = std::move(serial);
  }

  // Runs adb with optional -s <serial> and 10s timeout, returning combined output.
  bool Run(const std::shared_ptr<platform::CancelToken>& cancel,
           const std::vector<std::string>& arguments, std::string* output, std::string* error,
           int timeout_ms = 10000) const;

  // Resolves serial_ via `adb get-serialno`.
  bool Resolve(const std::shared_ptr<platform::CancelToken>& cancel, std::string* error);

  // Starts SupervisorService via `adb shell am start-foreground-service`.
  bool StartSupervisor(const std::shared_ptr<platform::CancelToken>& cancel,
                       std::string* error) const;

  // Maps an ephemeral local TCP port to remote via `adb forward tcp:0 <remote>`.
  bool Forward(const std::shared_ptr<platform::CancelToken>& cancel, const std::string& remote,
               uint16_t* local_port, std::string* error) const;

  // Removes one previously created forward mapping (5s timeout, independent of cancel).
  bool RemoveForward(uint16_t local_port, std::string* error) const;

 private:
  std::string serial_;
};

// Owns one device selection and the single `adb reverse` mapping it acquired.
class ReverseBridge {
 public:
  explicit ReverseBridge(std::string serial = "") : device_(std::move(serial)) {}

  Device& device() {
    return device_;
  }
  const Device& device() const {
    return device_;
  }
  uint16_t device_port() const {
    return device_port_;
  }
  void set_device_port(uint16_t port) {
    device_port_ = port;
  }

  // Resolves the device and creates `adb reverse --no-rebind tcp:<port> tcp:<host_port>`,
  // retrying with a random port up to 3 attempts on listener collisions.
  bool Open(const std::shared_ptr<platform::CancelToken>& cancel, uint16_t host_port,
            std::string* error);

  // Invokes `adb shell -T content read --uri
  // 'content://com.github.rosetta.app.rose/attach/<port>/<token>'` and validates the AttachResult
  // protobuf reply.
  bool Attach(const std::shared_ptr<platform::CancelToken>& cancel, const std::string& token,
              std::string* error) const;

  // Removes only the mapping acquired by Open (5s timeout).
  bool Close(std::string* error) const;

 private:
  Device device_;
  uint16_t device_port_ = 0;
};

}  // namespace rose::adb
