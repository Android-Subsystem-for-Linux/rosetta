#pragma once

#include <unistd.h>

#include <iostream>
#include <string>
#include <vector>

namespace rose::runsc {

// Runs one `runsc` command line against the chosen Android device serial.
int Run(const std::vector<std::string>& args, const std::string& serial,
        int stdin_fd = STDIN_FILENO, std::ostream* stdout_stream = &std::cout,
        std::ostream* stderr_stream = &std::cerr);

}  // namespace rose::runsc
