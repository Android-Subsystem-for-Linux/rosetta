foreach(required FRIDA_SOURCE FRIDA_BUILD FRIDA_DEPS FRIDA_NDK FRIDA_NINJA)
  if(NOT DEFINED ${required} OR "${${required}}" STREQUAL "")
    message(FATAL_ERROR "Frida Gum 构建缺少参数 ${required}")
  endif()
endforeach()

if(NOT EXISTS "${FRIDA_SOURCE}/configure" OR
   NOT EXISTS "${FRIDA_SOURCE}/releng/meson/meson.py" OR
   NOT EXISTS "${FRIDA_SOURCE}/cpu_features/include/cpuinfo_aarch64.h")
  message(FATAL_ERROR "请先运行 git submodule update --init --recursive third_party/frida-gum")
endif()

file(MAKE_DIRECTORY "${FRIDA_BUILD}" "${FRIDA_DEPS}")
if(NOT EXISTS "${FRIDA_BUILD}/build.ninja")
  execute_process(
    COMMAND "${CMAKE_COMMAND}" -E env
            "ANDROID_NDK_ROOT=${FRIDA_NDK}"
            "FRIDA_DEPS=${FRIDA_DEPS}"
            "${FRIDA_SOURCE}/configure"
            --host=android-arm64
            --with-devkits=gum
            --disable-tests
            --with-frida-version=17.17.0
    WORKING_DIRECTORY "${FRIDA_BUILD}"
    RESULT_VARIABLE configure_result
    OUTPUT_VARIABLE configure_out
    ERROR_VARIABLE configure_err)
  if(NOT configure_result EQUAL 0)
    message(FATAL_ERROR "Frida Gum 配置失败：\n${configure_out}\n${configure_err}")
  endif()
endif()

execute_process(
  COMMAND "${FRIDA_NINJA}" -C "${FRIDA_BUILD}" gum/devkit/libfrida-gum.a
  RESULT_VARIABLE build_result
  OUTPUT_VARIABLE build_out
  ERROR_VARIABLE build_err)
if(NOT build_result EQUAL 0)
  message(FATAL_ERROR "Frida Gum 编译失败：\n${build_out}\n${build_err}")
endif()

if(NOT EXISTS "${FRIDA_BUILD}/gum/devkit/frida-gum.h" OR
   NOT EXISTS "${FRIDA_BUILD}/gum/devkit/libfrida-gum.a")
  message(FATAL_ERROR "Frida Gum devkit 缺少头文件或静态库")
endif()
message(STATUS "Frida Gum android-arm64 devkit 已就绪")
