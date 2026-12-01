#pragma once

#include <map>
#include <ostream>
#include <string>
#include <string_view>

namespace rose::runsc {

// Reads metadata from a gVisor statefile (`gVisorSF` magic + 8B BE len + JSON map + optional
// 32-byte HMAC-SHA256 when `key` is non-empty).
bool ReadStatefileMetadata(const std::string& path, std::string_view key,
                           std::map<std::string, std::string>* metadata, std::string* error);

// Inspects a statefile, printing either all sorted keys or the value of `get_key`.
bool InspectStatefile(const std::string& path, std::string_view key, const std::string& get_key,
                      std::ostream* out, std::string* error);

}  // namespace rose::runsc
