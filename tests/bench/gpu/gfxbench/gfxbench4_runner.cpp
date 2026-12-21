// Headless EGL PBuffer runner for Kishonti GFXBench 4.0 (GLES 3.0 / 3.1 offscreen tests).
// Avoids Poco/Qt/GLFW/window-system dependencies and emits one structured JSON line on stdout.

#include <cstdint>
#include <cstdio>
#include <memory>
#include <string>

#include "graphics/eglgraphicscontext.h"
#include "schemas/apidefinition.h"
#include "schemas/descriptors.h"
#include "testfw.h"
#include "tests/bench/gpu/gfxbench/gfxbench_runner_common.h"

namespace {

using gfxbench_runner::Options;

bool LoadDescriptor(const Options& opts, tfw::Descriptor* desc, int32_t* es_major,
                    int32_t* es_minor) {
  std::string cfg;
  if (!gfxbench_runner::LoadDescriptorBase(opts, desc, &cfg)) {
    return false;
  }
  for (const auto& api : desc->env().graphics().versions()) {
    if (api.type() == tfw::ApiDefinition::ES) {
      *es_major = api.major();
      *es_minor = api.minor();
      return true;
    }
  }
  std::fprintf(stderr, "config %s declares no OpenGL ES version\n", cfg.c_str());
  return false;
}

int RunBenchmark(const Options& opts, FILE* json_out) {
  tfw::Descriptor desc;
  int32_t es_major = 3, es_minor = 0;
  if (!LoadDescriptor(opts, &desc, &es_major, &es_minor)) {
    return 1;
  }

  EGLGraphicsContext ctx;
  ctx.setVerboseLogging(false);
  ctx.setContextVersion(es_major, es_minor);
  if (!ctx.initPBufferSurface(gfxbench_runner::kSurfaceWidth, gfxbench_runner::kSurfaceHeight)) {
    std::fprintf(stderr, "initPBufferSurface(%dx%d) failed for ES %d.%d\n",
                 gfxbench_runner::kSurfaceWidth, gfxbench_runner::kSurfaceHeight, es_major,
                 es_minor);
    return 1;
  }

  gfxbench_runner::ConfigureDescriptorEnv(opts, ctx.surfaceWidth(), ctx.surfaceHeight(), &desc);

  tfw::TestFactory factory = tfw::TestFactory::test_factory(desc.factoryMethod().c_str());
  std::unique_ptr<tfw::TestBase> test(factory.valid() ? factory.create_test() : nullptr);
  if (!test) {
    std::fprintf(stderr, "failed to create test %s (%s)\n", opts.test_id.c_str(),
                 desc.factoryMethod().c_str());
    ctx.destroy();
    return 1;
  }

  test->setName(desc.testId().c_str());
  test->setConfig(desc.toJsonString());
  test->setGraphicsContext(&ctx);
  const bool init_ok = test->init();
  if (init_ok) {
    test->run();
  }
  const std::string raw = test->result();
  // TestBaseGFX::run() detaches the graphics context before returning; re-attach so
  // GL object teardown inside test->terminate() and ~TestBase() runs with a valid context.
  ctx.makeCurrent();
  test->terminate();
  test.reset();
  ctx.detachThread();
  ctx.destroy();

  return gfxbench_runner::EmitResult(opts, nullptr, init_ok, raw, json_out);
}

}  // namespace

int main(int argc, char** argv) {
  return gfxbench_runner::RunMain(argc, argv, "", RunBenchmark);
}
