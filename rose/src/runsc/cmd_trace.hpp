#pragma once

#include <ostream>
#include <string>
#include <vector>

#include "cli/flags.hpp"
#include "rosetta/runsc/runsc.pb.h"

namespace rose::runsc {

cli::ParseStatus ParseTraceCommand(const std::vector<std::string>& args, std::ostream* help_out,
                                   rosetta::runsc::Start* out_start, std::string* error);

}  // namespace rose::runsc
