foreach(required GOMOBILE TOOLS_BIN NDK_HOME REPO_ROOT GO_ROOT OUTPUT)
  if(NOT DEFINED ${required})
    message(FATAL_ERROR "gomobile 缺少参数 ${required}")
  endif()
endforeach()

get_filename_component(out_dir "${OUTPUT}" DIRECTORY)
file(MAKE_DIRECTORY "${out_dir}")

set(ENV{ANDROID_NDK_HOME} "${NDK_HOME}")
set(ENV{GOMODCACHE} "${REPO_ROOT}/.tools/gomodcache")
set(ENV{GOCACHE} "${REPO_ROOT}/.tools/gocache")
set(ENV{GOPATH} "${REPO_ROOT}/.tools/gopath")
file(MAKE_DIRECTORY "${REPO_ROOT}/.tools/tmp")
set(ENV{GOTMPDIR} "${REPO_ROOT}/.tools/tmp")
set(ENV{TMPDIR} "${REPO_ROOT}/.tools/tmp")
set(ENV{PATH} "${TOOLS_BIN}:$ENV{PATH}")
set(ENV{CGO_ENABLED} "1")
# :core 只产 libgojni.so;执行进程由 UniFFI 加载独立 Rust 库。
set(ENV{CGO_LDFLAGS} "-llog -lm -ldl")

set(ENV{GOFLAGS} "-buildvcs=false")

execute_process(
  COMMAND "${GOMOBILE}" bind
          -target android/arm64 -androidapi 26
          -tags rosetta_mobile_assets
          -javapkg com.github.rosetta.gobind
          -ldflags "-extldflags=-Wl,-z,max-page-size=16384"
          -o "${OUTPUT}" ./bind ./pkg/hosted/proxy ./pkg/system/sentry ./pkg/system/gofer
  WORKING_DIRECTORY "${GO_ROOT}"
  RESULT_VARIABLE result)
if(NOT result EQUAL 0)
  message(FATAL_ERROR "gomobile bind 失败(rc=${result})")
endif()
