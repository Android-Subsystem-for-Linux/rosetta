// Headless dual-backend (EGL PBuffer ES 3.2 + Headless Vulkan) runner for Kishonti GFXBench 5.0
// (Aztec Ruins offscreen tests). Emits one structured JSON line on stdout.

#include <cstdint>
#include <cstdio>
#include <memory>
#include <string>

#include "graphics/eglgraphicscontext.h"
#include "graphics/vulkangraphicscontext.h"
#include "schemas/apidefinition.h"
#include "schemas/descriptors.h"
#include "testfw.h"
#include "tests/bench/gpu/gfxbench/gfxbench_runner_common.h"

namespace {

using gfxbench_runner::Options;

enum class ApiKind { kGles, kVulkan };

bool LoadDescriptor(const Options& opts, tfw::Descriptor* desc, ApiKind* api_kind,
                    int32_t* es_major, int32_t* es_minor) {
  std::string cfg;
  if (!gfxbench_runner::LoadDescriptorBase(opts, desc, &cfg)) {
    return false;
  }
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

int RunBenchmark(const Options& opts, FILE* json_out) {
  tfw::Descriptor desc;
  ApiKind api_kind = ApiKind::kGles;
  int32_t es_major = 3, es_minor = 1;
  if (!LoadDescriptor(opts, &desc, &api_kind, &es_major, &es_minor)) {
    return 1;
  }

  std::unique_ptr<EGLGraphicsContext> egl_ctx;
  std::unique_ptr<VulkanGraphicsContext> vk_ctx;
  GraphicsContext* ctx = nullptr;
  int32_t width = gfxbench_runner::kSurfaceWidth;
  int32_t height = gfxbench_runner::kSurfaceHeight;

  if (api_kind == ApiKind::kGles) {
    egl_ctx = std::make_unique<EGLGraphicsContext>();
    egl_ctx->setVerboseLogging(false);
    egl_ctx->setContextVersion(es_major, es_minor);
    if (!egl_ctx->initPBufferSurface(gfxbench_runner::kSurfaceWidth,
                                     gfxbench_runner::kSurfaceHeight)) {
      std::fprintf(stderr, "initPBufferSurface(%dx%d) failed for ES %d.%d\n",
                   gfxbench_runner::kSurfaceWidth, gfxbench_runner::kSurfaceHeight, es_major,
                   es_minor);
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

  gfxbench_runner::ConfigureDescriptorEnv(opts, width, height, &desc);

  tfw::TestFactory factory = tfw::TestFactory::test_factory(desc.factoryMethod().c_str());
  std::unique_ptr<tfw::TestBase> test(factory.valid() ? factory.create_test() : nullptr);
  if (!test) {
    std::fprintf(stderr, "failed to create test %s (%s)\n", opts.test_id.c_str(),
                 desc.factoryMethod().c_str());
    if (egl_ctx) {
      egl_ctx->destroy();
    }
    if (vk_ctx) {
      vk_ctx->destroy();
    }
    return 1;
  }

  test->setName(desc.testId().c_str());
  test->setConfig(desc.toJsonString());
  test->setGraphicsContext(ctx);
  const bool init_ok = test->init();
  if (init_ok) {
    test->run();
  }
  const std::string raw = test->result();
  // TestBaseGFX::run() detaches the graphics context before returning; re-attach so
  // OGL_instance::~OGL_instance() inside test->terminate() deletes GL objects with a valid context.
  ctx->makeCurrent();
  test->terminate();
  test.reset();
  ctx->detachThread();
  if (egl_ctx) {
    egl_ctx->destroy();
  }
  if (vk_ctx) {
    vk_ctx->destroy();
  }

  return gfxbench_runner::EmitResult(opts, (api_kind == ApiKind::kVulkan) ? "vulkan" : "gles",
                                     init_ok, raw, json_out);
}

}  // namespace

int main(int argc, char** argv) {
  return gfxbench_runner::RunMain(argc, argv, "ASTC", RunBenchmark);
}
