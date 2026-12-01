#pragma once

#include <iostream>
#include <memory>
#include <string>
#include <vector>

#include "platform/cancel.hpp"

namespace rose::docker {

// Runs `rose docker [--socket <addr>] [--context <name>]` against the chosen device serial.
int Run(const std::vector<std::string>& args, const std::string& serial,
        std::ostream* stdout_stream = &std::cout, std::ostream* stderr_stream = &std::cerr);

// Relays a single local client connection over an h2c CONNECT stream (`authority: docker`).
// Exposed for unit testing against a loopback HTTP/2 CONNECT server.
bool RelayConnection(const std::shared_ptr<platform::CancelToken>& cancel, uint16_t h2_port,
                     std::unique_ptr<class LocalConn> conn, std::string* error,
                     bool* dial_failed = nullptr);

}  // namespace rose::docker
