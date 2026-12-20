// Shared CLI, descriptor, result emission, stdout-redirection, and logger boilerplate for
// headless Kishonti GFXBench 4.0 and 5.0 runners.

#pragma once

#include <unistd.h>

#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <string>

#include "ng/json.h"
#include "ng/log.h"
#include "schemas/descriptors.h"
#include "schemas/result.h"

namespace gfxbench_runner {

constexpr int32_t kSurfaceWidth = 640;
constexpr int32_t kSurfaceHeight = 480;

struct Options {
  std::string test_id;
  std::string config_dir;
  std::string data_dir;
  std::string write_dir;
  std::string texture_type;
  int play_time_ms = -1;
};

inline std::string JoinSlash(const std::string& base, const std::string& child) {
  return (!base.empty() && base.back() == '/') ? (base + child) : (base + "/" + child);
}

inline bool ParseArgs(int argc, char** argv, Options* out) {
  for (int i = 1; i < argc; ++i) {
    std::string arg = argv[i];
    if (i + 1 >= argc) {
      std::fprintf(stderr, "missing value for %s\n", arg.c_str());
      return false;
    }
    const std::string val = argv[++i];
    if (arg == "--test") {
      out->test_id = val;
    } else if (arg == "--config-dir") {
      out->config_dir = val;
    } else if (arg == "--data-dir") {
      out->data_dir = val;
    } else if (arg == "--write-dir") {
      out->write_dir = val;
    } else if (arg == "--play-time") {
      char* end = nullptr;
      long ms = std::strtol(val.c_str(), &end, 10);
      if (end == val.c_str() || *end != '\0' || ms < 1000) {
        std::fprintf(stderr, "invalid --play-time %s (must be integer >= 1000 ms)\n", val.c_str());
        return false;
      }
      out->play_time_ms = static_cast<int>(ms);
    } else if (arg == "--texture-type") {
      if (val != "Auto" && val != "ETC2" && val != "ASTC") {
        std::fprintf(stderr, "invalid --texture-type %s\n", val.c_str());
        return false;
      }
      out->texture_type = val;
    } else {
      std::fprintf(stderr, "unknown argument: %s\n", arg.c_str());
      return false;
    }
  }
  return !out->test_id.empty() && !out->config_dir.empty() && !out->data_dir.empty();
}

inline bool LoadDescriptorBase(const Options& opts, tfw::Descriptor* desc, std::string* cfg_out) {
  const std::string cfg = JoinSlash(opts.config_dir, opts.test_id + ".json");
  std::string err;
  if (!desc->fromJsonFile(cfg, &err)) {
    std::fprintf(stderr, "failed to load %s: %s\n", cfg.c_str(), err.c_str());
    return false;
  }
  if (opts.play_time_ms > 0) {
    desc->setRawConfig("play_time", static_cast<double>(opts.play_time_ms));
  }
  if (!opts.texture_type.empty()) {
    desc->setRawConfig("texture_type", opts.texture_type);
  }
  *cfg_out = cfg;
  return true;
}

inline void ConfigureDescriptorEnv(const Options& opts, int32_t width, int32_t height,
                                   tfw::Descriptor* desc) {
  const std::string prefix = desc->dataPrefix().empty() ? "gfx" : desc->dataPrefix();
  const std::string read_path = JoinSlash(JoinSlash(opts.data_dir, prefix), "");
  const std::string write_path = opts.write_dir.empty() ? read_path : JoinSlash(opts.write_dir, "");
  desc->env().setWidth(width);
  desc->env().setHeight(height);
  desc->env().setReadPath(read_path);
  desc->env().setWritePath(write_path);
}

inline int EmitResult(const Options& opts, const char* api_name, bool init_ok,
                      const std::string& raw, FILE* json_out) {
  tfw::ResultGroup group;
  std::string err;
  if (!tfw::ResultGroup::fromJsonString(raw, &group, &err) || group.results().empty()) {
    std::fprintf(stderr, "invalid result JSON (%s): %s\n", err.c_str(), raw.c_str());
    return 1;
  }
  const tfw::Result& res = group.results().front();
  ng::JsonValue obj;
  obj["test_id"] = opts.test_id;
  if (api_name != nullptr) {
    obj["api"] = api_name;
  }
  obj["fps"] = res.gfxResult().fps();
  obj["frames"] = static_cast<double>(res.gfxResult().frameCount());
  obj["score"] = res.score();
  obj["unit"] = res.unit();
  obj["elapsed_ms"] = static_cast<double>(res.elapsedTime());
  obj["renderer"] = res.gfxResult().renderer();
  obj["gl_version"] = res.gfxResult().graphicsVersion();
  obj["status"] = res.statusString();
  if (!res.errorString().empty()) {
    obj["error"] = res.errorString();
  }
  std::string line;
  obj.toString(line, true);
  std::fprintf(json_out, "%s\n", line.c_str());
  std::fflush(json_out);
  return (init_ok && res.status() == tfw::Result::OK && res.gfxResult().fps() > 0.0) ? 0 : 1;
}

template <typename RunFn>
inline int RunMain(int argc, char** argv, const char* default_texture_type, RunFn run_benchmark) {
  Options opts;
  opts.texture_type = default_texture_type;
  if (!ParseArgs(argc, argv, &opts)) {
    std::fprintf(stderr,
                 "usage: %s --test <id> --config-dir <dir> --data-dir <dir> "
                 "[--write-dir <dir>] [--play-time <ms>] [--texture-type Auto|ETC2|ASTC]\n",
                 argv[0]);
    return 2;
  }
  // Route upstream KCL/NGLOG stdout prints to stderr so stdout carries only one JSON line.
  int json_fd = dup(STDOUT_FILENO);
  FILE* json_out =
      (json_fd >= 0 && dup2(STDERR_FILENO, STDOUT_FILENO) >= 0) ? fdopen(json_fd, "w") : nullptr;
  if (!json_out) {
    if (json_fd >= 0) {
      close(json_fd);
    }
    std::perror("redirect stdout");
    return 1;
  }
  ng::Logger logger;
  ng::LogSinkCerr cerr_sink;
  logger.addSink(&cerr_sink);
  ng::Logger::setTheGlobal(&logger);
  const int rc = run_benchmark(opts, json_out);
  ng::Logger::setTheGlobal(nullptr);
  std::fclose(json_out);
  return rc;
}

}  // namespace gfxbench_runner
