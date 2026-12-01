#pragma once

#include <cstdint>
#include <iostream>
#include <memory>
#include <string>

#include "platform/cancel.hpp"
#include "rosetta/runsc/runsc.pb.h"

namespace rose::runsc {

struct PortForwardConfig {
  uint16_t local_port = 0;
  std::string unix_path;
};

int RunPortForward(const std::shared_ptr<platform::CancelToken>& cancel, const std::string& serial,
                   const PortForwardConfig& config, const rosetta::runsc::Start& start,
                   std::ostream* stdout_stream = &std::cout,
                   std::ostream* stderr_stream = &std::cerr);

}  // namespace rose::runsc
