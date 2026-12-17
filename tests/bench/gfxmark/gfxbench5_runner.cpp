// Headless dual-backend (EGL PBuffer ES 3.2 + Headless Vulkan) runner for Kishonti GFXBench 5.0
// (Aztec Ruins offscreen tests). Emits one structured JSON line on stdout.

#include <unistd.h>

#include <cstdio>
#include <cstdlib>
#include <memory>
#include <string>

#include "graphics/eglgraphicscontext.h"
#include "graphics/vulkangraphicscontext.h"
#include "ng/json.h"
#include "ng/log.h"
#include "schemas/apidefinition.h"
#include "schemas/descriptors.h"
#include "schemas/result.h"
#include "testfw.h"

namespace {

constexpr int32_t kSurfaceWidth = 640;
constexpr int32_t kSurfaceHeight = 480;

enum class ApiKind { kGles, kVulkan };

struct Options {
  std::string test_id;
  std::string config_dir;
  std::string data_dir;
  std::string write_dir;
  std::string texture_type = "ASTC";
  int play_time_ms = -1;
};

std::string JoinSlash(const std::string& base, const std::string& child) {
  return (!base.empty() && base.back() == '/') ? (base + child) : (base + "/" + child);
}

bool ParseArgs(int argc, char** argv, Options* out) {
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

bool LoadDescriptor(const Options& opts, tfw::Descriptor* desc, ApiKind* api_kind,
                    int32_t* es_major, int32_t* es_minor) {
  const std::string cfg = JoinSlash(opts.config_dir, opts.test_id + ".json");
  std::string err;
  if (!desc->fromJsonFile(cfg, &err)) {
    std::fprintf(stderr, "failed to load %s: %s\n", cfg.c_str(), err.c_str());
    return false;
  }
  if (opts.play_time_ms > 0)
    desc->setRawConfig("play_time", static_cast<double>(opts.play_time_ms));
  if (!opts.texture_type.empty())
    desc->setRawConfig("texture_type", opts.texture_type);
  for (const auto& api : desc->env().graphics().versions()) {
    if (api.type() == tfw::ApiDefinition::VULKAN) {
      *api_kind = ApiKind::kVulkan;
      return true;
    }
  }
  for (const auto& api : desc->env().graphics().versions()) {
    if (api.type() == tfw::ApiDefinition::ES) {
      *api_kind = ApiKind::kGles;
      *es_major = api.major();
      *es_minor = api.minor();
      return true;
    }
  }
  std::fprintf(stderr, "config %s declares neither Vulkan nor OpenGL ES\n", cfg.c_str());
  return false;
}

int EmitResult(const Options& opts, ApiKind api_kind, bool init_ok, const std::string& raw,
               FILE* json_out) {
  tfw::ResultGroup group;
  std::string err;
  if (!tfw::ResultGroup::fromJsonString(raw, &group, &err) || group.results().empty()) {
    std::fprintf(stderr, "invalid result JSON (%s): %s\n", err.c_str(), raw.c_str());
    return 1;
  }
  const tfw::Result& res = group.results().front();
  ng::JsonValue obj;
  obj["test_id"] = opts.test_id;
  obj["api"] = (api_kind == ApiKind::kVulkan) ? "vulkan" : "gles";
  obj["fps"] = res.gfxResult().fps();
  obj["frames"] = static_cast<double>(res.gfxResult().frameCount());
  obj["score"] = res.score();
  obj["unit"] = res.unit();
  obj["elapsed_ms"] = static_cast<double>(res.elapsedTime());
  obj["renderer"] = res.gfxResult().renderer();
  obj["gl_version"] = res.gfxResult().graphicsVersion();
  obj["status"] = res.statusString();
  if (!res.errorString().empty())
    obj["error"] = res.errorString();
  std::string line;
  obj.toString(line, true);
  std::fprintf(json_out, "%s\n", line.c_str());
  std::fflush(json_out);
  return (init_ok && res.status() == tfw::Result::OK && res.gfxResult().fps() > 0.0) ? 0 : 1;
}

int RunBenchmark(const Options& opts, FILE* json_out) {
  tfw::Descriptor desc;
  ApiKind api_kind = ApiKind::kGles;
  int32_t es_major = 3, es_minor = 1;
  if (!LoadDescriptor(opts, &desc, &api_kind, &es_major, &es_minor))
    return 1;

  std::unique_ptr<EGLGraphicsContext> egl_ctx;
  std::unique_ptr<VulkanGraphicsContext> vk_ctx;
  GraphicsContext* ctx = nullptr;
  int32_t width = kSurfaceWidth;
  int32_t height = kSurfaceHeight;

  if (api_kind == ApiKind::kGles) {
    egl_ctx = std::make_unique<EGLGraphicsContext>();
    egl_ctx->setVerboseLogging(false);
    egl_ctx->setContextVersion(es_major, es_minor);
    if (!egl_ctx->initPBufferSurface(kSurfaceWidth, kSurfaceHeight)) {
      std::fprintf(stderr, "initPBufferSurface(%dx%d) failed for ES %d.%d\n", kSurfaceWidth,
                   kSurfaceHeight, es_major, es_minor);
      return 1;
    }
    width = egl_ctx->surfaceWidth();
    height = egl_ctx->surfaceHeight();
    ctx = egl_ctx.get();
  } else {
    vk_ctx = std::make_unique<VulkanGraphicsContext>();
    if (!vk_ctx->init()) {
      std::fprintf(stderr, "VulkanGraphicsContext::init() failed\n");
      return 1;
    }
    ctx = vk_ctx.get();
  }

  const std::string prefix = desc.dataPrefix().empty() ? "gfx" : desc.dataPrefix();
  const std::string read_path = JoinSlash(JoinSlash(opts.data_dir, prefix), "");
  const std::string write_path = opts.write_dir.empty() ? read_path : JoinSlash(opts.write_dir, "");
  desc.env().setWidth(width);
  desc.env().setHeight(height);
  desc.env().setReadPath(read_path);
  desc.env().setWritePath(write_path);

  tfw::TestFactory factory = tfw::TestFactory::test_factory(desc.factoryMethod().c_str());
  std::unique_ptr<tfw::TestBase> test(factory.valid() ? factory.create_test() : nullptr);
  if (!test) {
    std::fprintf(stderr, "failed to create test %s (%s)\n", opts.test_id.c_str(),
                 desc.factoryMethod().c_str());
    if (egl_ctx)
      egl_ctx->destroy();
    if (vk_ctx)
      vk_ctx->destroy();
    return 1;
  }

  test->setName(desc.testId().c_str());
  test->setConfig(desc.toJsonString());
  test->setGraphicsContext(ctx);
  const bool init_ok = test->init();
  if (init_ok)
    test->run();
  const std::string raw = test->result();
  // TestBaseGFX::run() detaches the graphics context before returning; re-attach so
  // OGL_instance::~OGL_instance() inside test->terminate() deletes GL objects with a valid context.
  ctx->makeCurrent();
  test->terminate();
  test.reset();
  ctx->detachThread();
  if (egl_ctx)
    egl_ctx->destroy();
  if (vk_ctx)
    vk_ctx->destroy();

  return EmitResult(opts, api_kind, init_ok, raw, json_out);
}

}  // namespace

int main(int argc, char** argv) {
  Options opts;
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
    if (json_fd >= 0)
      close(json_fd);
    std::perror("redirect stdout");
    return 1;
  }
  ng::Logger logger;
  ng::LogSinkCerr cerr_sink;
  logger.addSink(&cerr_sink);
  ng::Logger::setTheGlobal(&logger);
  const int rc = RunBenchmark(opts, json_out);
  ng::Logger::setTheGlobal(nullptr);
  std::fclose(json_out);
  return rc;
}
