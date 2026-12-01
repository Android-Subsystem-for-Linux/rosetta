#include "runsc/cmd_statefile.hpp"

#include <mbedtls/md.h>

#include <cstdint>
#include <cstring>
#include <fstream>
#include <nlohmann/json.hpp>
#include <string>
#include <vector>

#include "runsc/edge_session.hpp"

namespace rose::runsc {

namespace {

constexpr char kStatefileMagic[8] = {'g', 'V', 'i', 's', 'o', 'r', 'S', 'F'};
constexpr uint64_t kMaxMetadataSize = 16ULL * 1024ULL * 1024ULL;
constexpr size_t kHmacSize = 32;

}  // namespace

bool ReadStatefileMetadata(const std::string& path, std::string_view key,
                           std::map<std::string, std::string>* metadata, std::string* error) {
  std::ifstream file(path, std::ios::binary);
  if (!file.is_open()) {
    if (error != nullptr) {
      *error = "open " + path + ": failed";
    }
    return false;
  }

  char magic[8]{};
  if (!file.read(magic, sizeof(magic))) {
    if (error != nullptr) {
      *error = "unexpected EOF reading magic header";
    }
    return false;
  }
  if (std::memcmp(magic, kStatefileMagic, sizeof(kStatefileMagic)) != 0) {
    if (error != nullptr) {
      *error = "bad magic header";
    }
    return false;
  }

  unsigned char len_buf[8]{};
  if (!file.read(reinterpret_cast<char*>(len_buf), sizeof(len_buf))) {
    if (error != nullptr) {
      *error = "unexpected EOF reading metadata length";
    }
    return false;
  }
  uint64_t meta_len = 0;
  for (unsigned char b : len_buf) {
    meta_len = (meta_len << 8) | b;
  }
  if (meta_len > kMaxMetadataSize) {
    if (error != nullptr) {
      *error = "metadata length invalid, maximum size is " + std::to_string(kMaxMetadataSize);
    }
    return false;
  }

  std::string raw_meta(static_cast<size_t>(meta_len), '\0');
  if (meta_len > 0 && !file.read(raw_meta.data(), static_cast<std::streamsize>(meta_len))) {
    if (error != nullptr) {
      *error = "unexpected EOF reading metadata";
    }
    return false;
  }

  if (!key.empty()) {
    unsigned char stored_hmac[kHmacSize]{};
    if (!file.read(reinterpret_cast<char*>(stored_hmac), sizeof(stored_hmac))) {
      if (error != nullptr) {
        *error = "unexpected EOF reading metadata HMAC";
      }
      return false;
    }
    const mbedtls_md_info_t* md_info = mbedtls_md_info_from_type(MBEDTLS_MD_SHA256);
    if (md_info == nullptr) {
      if (error != nullptr) {
        *error = "SHA-256 unavailable";
      }
      return false;
    }
    mbedtls_md_context_t ctx;
    mbedtls_md_init(&ctx);
    unsigned char computed[kHmacSize]{};
    int rc = mbedtls_md_setup(&ctx, md_info, /*hmac=*/1);
    if (rc == 0) {
      rc = mbedtls_md_hmac_starts(&ctx, reinterpret_cast<const unsigned char*>(key.data()),
                                  key.size());
    }
    if (rc == 0) {
      rc = mbedtls_md_hmac_update(&ctx, reinterpret_cast<const unsigned char*>(magic),
                                  sizeof(magic));
    }
    if (rc == 0) {
      rc = mbedtls_md_hmac_update(&ctx, len_buf, sizeof(len_buf));
    }
    if (rc == 0 && !raw_meta.empty()) {
      rc = mbedtls_md_hmac_update(&ctx, reinterpret_cast<const unsigned char*>(raw_meta.data()),
                                  raw_meta.size());
    }
    if (rc == 0) {
      rc = mbedtls_md_hmac_finish(&ctx, computed);
    }
    mbedtls_md_free(&ctx);
    if (rc != 0) {
      if (error != nullptr) {
        *error = "HMAC-SHA256 failed: " + std::to_string(rc);
      }
      return false;
    }
    if (!ConstantTimeEquals(
            std::string_view(reinterpret_cast<const char*>(computed), kHmacSize),
            std::string_view(reinterpret_cast<const char*>(stored_hmac), kHmacSize))) {
      if (error != nullptr) {
        *error = "hash mismatch";
      }
      return false;
    }
  }

  nlohmann::json parsed;
  try {
    parsed = nlohmann::json::parse(raw_meta);
  } catch (const nlohmann::json::exception& e) {
    if (error != nullptr) {
      *error = e.what();
    }
    return false;
  }
  if (!parsed.is_object()) {
    if (error != nullptr) {
      *error = "metadata JSON is not an object";
    }
    return false;
  }

  metadata->clear();
  for (const auto& [k, v] : parsed.items()) {
    if (!v.is_string()) {
      if (error != nullptr) {
        *error = "metadata value for key \"" + k + "\" is not a string";
      }
      return false;
    }
    (*metadata)[k] = v.get<std::string>();
  }
  return true;
}

bool InspectStatefile(const std::string& path, std::string_view key, const std::string& get_key,
                      std::ostream* out, std::string* error) {
  std::map<std::string, std::string> metadata;
  if (!ReadStatefileMetadata(path, key, &metadata, error)) {
    return false;
  }
  if (!get_key.empty()) {
    auto it = metadata.find(get_key);
    if (it == metadata.end()) {
      if (error != nullptr) {
        *error = "镜像没有元数据键 \"" + get_key + "\"";
      }
      return false;
    }
    *out << it->second << "\n";
    return out->good();
  }
  for (const auto& [k, _] : metadata) {
    *out << k << "\n";
  }
  return out->good();
}

}  // namespace rose::runsc
