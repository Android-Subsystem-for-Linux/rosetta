#pragma once

#include <cstddef>
#include <cstdint>
#include <optional>
#include <string>

namespace rose::platform {

bool FillRandomBytes(uint8_t* out, size_t len, std::string* error);

// Generates an 8-byte cryptographically random token as 16 lowercase hex chars.
std::optional<std::string> RandomTokenHex(std::string* error);

// Generates a random unprivileged TCP port in [1024, 65535].
std::optional<uint16_t> RandomEphemeralPort(std::string* error);

}  // namespace rose::platform
