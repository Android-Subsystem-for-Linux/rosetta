#include "runsc/runsc_cmd.hpp"

#include <errno.h>
#include <unistd.h>

#include <cstring>
#include <fstream>
#include <string>

#include "platform/cancel.hpp"
#include "runsc/cmd_line.hpp"
#include "runsc/cmd_metric_server.hpp"
#include "runsc/cmd_port_forward.hpp"
#include "runsc/edge_session.hpp"

namespace rose::runsc {

int Run(const std::vector<std::string>& args, const std::string& serial, int stdin_fd,
        std::ostream* stdout_stream, std::ostream* stderr_stream) {
  CommandLine cmd(stdout_stream, serial);
  rosetta::runsc::Start start;
  std::string err;
  auto status = cmd.Parse(args, &start, &err);
  if (status == cli::ParseStatus::kHelp) {
    return 0;
  }
  if (status == cli::ParseStatus::kError) {
    *stderr_stream << err << "\n";
    return 2;
  }
  if (cmd.local_action()) {
    if (!cmd.local_action()(&err)) {
      *stderr_stream << err << "\n";
      return 1;
    }
    return 0;
  }

  std::ofstream file_out;
  std::ostream* out = stdout_stream;
  if (!cmd.stdout_path().empty()) {
    file_out.open(cmd.stdout_path(), std::ios::binary | std::ios::trunc);
    if (!file_out.is_open()) {
      *stderr_stream << "runsc: create \"" << cmd.stdout_path() << "\": " << std::strerror(errno)
                     << "\n";
      return 1;
    }
    out = &file_out;
  }

  platform::SignalScope signals;
  auto root_cancel = signals.token();

  int code = 0;
  if (cmd.metric_server().has_value()) {
    if (!RunMetricServer(root_cancel, cmd.device(), *cmd.metric_server(), out, &err)) {
      *stderr_stream << "runsc metric-server: " << err << "\n";
      code = 1;
    }
  } else if (cmd.port_forward().has_value()) {
    code =
        RunPortForward(root_cancel, cmd.device(), *cmd.port_forward(), start, out, stderr_stream);
  } else {
    EdgeSession session;
    session.set_start(std::move(start));
    session.set_stdin_reader([stdin_fd](void* buf, size_t cap, std::string* read_err) -> ssize_t {
      if (stdin_fd < 0) {
        return 0;
      }
      while (true) {
        ssize_t n = ::read(stdin_fd, buf, cap);
        if (n < 0 && errno == EINTR) {
          continue;
        }
        if (n < 0 && read_err != nullptr) {
          *read_err = std::strerror(errno);
        }
        return n;
      }
    });
    session.set_stdout_writer([out](const void* buf, size_t len, std::string* write_err) {
      out->write(static_cast<const char*>(buf), static_cast<std::streamsize>(len));
      out->flush();
      if (!out->good()) {
        if (write_err != nullptr) {
          *write_err = "stdout write failed";
        }
        return false;
      }
      return true;
    });
    session.set_stderr_writer([stderr_stream](const void* buf, size_t len, std::string*) {
      stderr_stream->write(static_cast<const char*>(buf), static_cast<std::streamsize>(len));
      stderr_stream->flush();
      return true;
    });
    code = session.Run(root_cancel, cmd.device());
    if (code == 0 && !cmd.retained_id().empty()) {
      *out << cmd.retained_id() << "\n";
      out->flush();
      if (!out->good()) {
        *stderr_stream << "runsc: 容器 \"" << cmd.retained_id() << "\" 已启动，但无法输出 ID\n";
        code = 1;
      }
    }
  }

  if (file_out.is_open()) {
    file_out.flush();
    file_out.close();
    if (file_out.fail() && code == 0) {
      *stderr_stream << "runsc: close \"" << cmd.stdout_path() << "\" failed\n";
      code = 1;
    }
  }
  return code;
}

}  // namespace rose::runsc
