# 构建期计算 Rust 静态库的内容哈希，使 Go 缓存不会复用旧 native 链接结果。
foreach(required GOMOBILE TOOLS_BIN NDK_HOME REPO_ROOT GO_ROOT SHIM_A SHIM_INCLUDE FRIDA_A OUTPUT)
  if(NOT DEFINED ${required})
    message(FATAL_ERROR "gomobile 缺少参数 ${required}")
  endif()
endforeach()
if(NOT EXISTS "${SHIM_A}" OR NOT EXISTS "${FRIDA_A}")
  message(FATAL_ERROR "Rust shim 或 Frida Gum 静态库不存在")
endif()

file(SHA256 "${SHIM_A}" native_hash)
file(SHA256 "${FRIDA_A}" frida_hash)
string(APPEND native_hash "${frida_hash}")
get_filename_component(shim_dir "${SHIM_A}" DIRECTORY)
get_filename_component(frida_dir "${FRIDA_A}" DIRECTORY)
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
set(ENV{CGO_CFLAGS} "-I${SHIM_INCLUDE}")
set(ENV{CGO_LDFLAGS}
    "-L${shim_dir} -la64shim -L${frida_dir} -lfrida-gum -llog -lunwind -lm -ldl -Wl,--no-undefined -Wl,-u,rosetta_early_reserve")

set(ENV{GOFLAGS} "-buildvcs=false")

execute_process(
  COMMAND "${GOMOBILE}" bind
          -target android/arm64 -androidapi 26
          -javapkg com.github.rosetta.gobind
          -ldflags "-extldflags=-Wl,-z,max-page-size=16384 -X github.com/LukeXeon/rosetta/core/bind.nativeHash=${native_hash}"
          -o "${OUTPUT}" ./bind
  WORKING_DIRECTORY "${GO_ROOT}"
  RESULT_VARIABLE result)
if(NOT result EQUAL 0)
  message(FATAL_ERROR "gomobile bind 失败(rc=${result})")
endif()
