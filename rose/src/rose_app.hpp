#pragma once

#include <unistd.h>

#include <iostream>
#include <string>
#include <vector>

#include "cli/flags.hpp"

namespace rose {

struct RootCommand {
  std::string device;
  std::string subcommand;
  std::vector<std::string> args;

  cli::ParseStatus Parse(const std::vector<std::string>& raw_args, std::ostream* help_out,
                         std::string* error);
};

// Executes one top-level `rose [--device <serial>] <runsc|docker> ...` invocation.
int RunRose(const std::vector<std::string>& args, int stdin_fd = STDIN_FILENO,
            std::ostream* stdout_stream = &std::cout, std::ostream* stderr_stream = &std::cerr);

}  // namespace rose
