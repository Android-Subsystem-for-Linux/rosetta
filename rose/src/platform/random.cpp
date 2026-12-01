#include "platform/random.hpp"

#include <absl/strings/escaping.h>
#include <errno.h>
#include <sys/random.h>

#include <cstring>

namespace rose::platform {

bool FillRandomBytes(uint8_t* out, size_t len, std::string* error) {
  size_t done = 0;
  while (done < len) {
    ssize_t n = ::getrandom(out + done, len - done, 0);
    if (n < 0) {
      if (errno == EINTR) {
        continue;
      }
      if (error != nullptr) {
        *error = std::string("getrandom: ") + std::strerror(errno);
      }
      return false;
    }
    done += static_cast<size_t>(n);
  }
  return true;
}

std::optional<std::string> RandomTokenHex(std::string* error) {
  uint8_t bytes[8]{};
  if (!FillRandomBytes(bytes, sizeof(bytes), error)) {
    return std::nullopt;
  }
  return absl::BytesToHexString(
      absl::string_view(reinterpret_cast<const char*>(bytes), sizeof(bytes)));
}

std::optional<uint16_t> RandomEphemeralPort(std::string* error) {
  uint8_t bytes[2]{};
  if (!FillRandomBytes(bytes, sizeof(bytes), error)) {
    return std::nullopt;
  }
  uint16_t raw = static_cast<uint16_t>(bytes[0]) | (static_cast<uint16_t>(bytes[1]) << 8u);
  return static_cast<uint16_t>(1024u + (raw % (65536u - 1024u)));
}

}  // namespace rose::platform
