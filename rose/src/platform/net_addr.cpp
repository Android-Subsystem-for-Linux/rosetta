#include <arpa/inet.h>
#include <netinet/in.h>

#include <cstdint>
#include <string>
#include <string_view>

#include "platform/net.hpp"

namespace rose::platform {

bool SplitHostPort(std::string_view address, std::string* host, std::string* port,
                   std::string* error) {
  if (address.empty()) {
    if (error != nullptr) {
      *error = "missing port in address";
    }
    return false;
  }
  if (address.front() == '[') {
    size_t close = address.find(']');
    if (close == std::string_view::npos) {
      if (error != nullptr) {
        *error = "missing ']' in address";
      }
      return false;
    }
    if (close + 1 >= address.size() || address[close + 1] != ':') {
      if (error != nullptr) {
        *error = "missing port in address";
      }
      return false;
    }
    std::string_view h = address.substr(1, close - 1);
    std::string_view p = address.substr(close + 2);
    if (p.find(':') != std::string_view::npos || p.find('[') != std::string_view::npos ||
        p.find(']') != std::string_view::npos) {
      if (error != nullptr) {
        *error = "too many colons in address";
      }
      return false;
    }
    *host = std::string(h);
    *port = std::string(p);
    return true;
  }
  size_t colon = address.rfind(':');
  if (colon == std::string_view::npos) {
    if (error != nullptr) {
      *error = "missing port in address";
    }
    return false;
  }
  std::string_view h = address.substr(0, colon);
  std::string_view p = address.substr(colon + 1);
  if (h.find(':') != std::string_view::npos) {
    if (error != nullptr) {
      *error = "too many colons in address";
    }
    return false;
  }
  *host = std::string(h);
  *port = std::string(p);
  return true;
}

bool IsLoopbackIp(std::string_view host) {
  std::string ip(host);
  struct in_addr v4{};
  if (::inet_pton(AF_INET, ip.c_str(), &v4) == 1) {
    uint32_t addr = ntohl(v4.s_addr);
    return ((addr >> 24u) & 0xffu) == 127u;
  }
  struct in6_addr v6{};
  if (::inet_pton(AF_INET6, ip.c_str(), &v6) == 1) {
    return IN6_IS_ADDR_LOOPBACK(&v6) != 0;
  }
  return false;
}

std::string JoinHostPort(std::string_view host, uint16_t port) {
  if (host.find(':') != std::string_view::npos) {
    return "[" + std::string(host) + "]:" + std::to_string(port);
  }
  return std::string(host) + ":" + std::to_string(port);
}

}  // namespace rose::platform
