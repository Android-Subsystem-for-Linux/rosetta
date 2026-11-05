# 作为 CMAKE_PROJECT_INCLUDE 注入 Box64 自身的 CMakeLists：Box64 的源码清单、宏与
# 链接设置只在它的 CMakeLists 维护。所有目标定义完成后，用其兼容层目标 mainobj 加
# x64rt 的 gate 组成 rosetta；Box64 的 interpreter 与 dynarec 目标不进入链接。
cmake_language(DEFER DIRECTORY "${CMAKE_SOURCE_DIR}" CALL x64rt_add_targets)

function(x64rt_add_targets)
  if(DYNAREC OR BOX32)
    message(FATAL_ERROR "x64rt 不接入 Box64 的 dynarec 或 BOX32")
  endif()
  if(NOT X64RT_SHIM_DIR OR NOT X64RT_CARGO_TARGET_DIR)
    message(FATAL_ERROR "需要 X64RT_SHIM_DIR 与 X64RT_CARGO_TARGET_DIR")
  endif()

  set(generated "${CMAKE_BINARY_DIR}/x64rt")
  add_custom_command(
    OUTPUT "${generated}/x64rt_gate.h"
    COMMAND "${CMAKE_COMMAND}" -E env "CARGO_TARGET_DIR=${X64RT_CARGO_TARGET_DIR}"
            cargo run --quiet --locked
            --manifest-path "${X64RT_SHIM_DIR}/tools/x64rt-bindings/Cargo.toml" --
            header "${generated}/x64rt_gate.h"
    DEPENDS "${X64RT_SHIM_DIR}/abi/x64rt.rs"
            "${X64RT_SHIM_DIR}/tools/x64rt-bindings/src/main.rs"
    COMMENT "由 shim/abi/x64rt.rs 生成 x64rt gate 头文件"
    VERBATIM)

  add_custom_command(
    OUTPUT "${generated}/x64rt_wrappers.h"
    COMMAND "${CMAKE_COMMAND}" -E env "CARGO_TARGET_DIR=${X64RT_CARGO_TARGET_DIR}"
            cargo run --quiet --locked
            --manifest-path "${X64RT_SHIM_DIR}/tools/x64rt-bindings/Cargo.toml" --
            wrappers "${CMAKE_BINARY_DIR}/compile_commands.json" "${generated}/x64rt_wrappers.h"
    DEPENDS "${BOX64_ROOT}/src/wrapped/generated/wrapper.c"
            "${X64RT_SHIM_DIR}/tools/x64rt-bindings/src/main.rs"
    COMMENT "由 Box64 的 ARM64 isSimpleWrapper 生成 x64rt bridge 直接调用的 wrapper 清单"
    VERBATIM)

  add_executable(rosetta "${X64RT_SHIM_DIR}/x64rt/src/gate.c" "${generated}/x64rt_gate.h"
                 "${generated}/x64rt_wrappers.h")
  target_include_directories(rosetta PRIVATE "${generated}" "${BOX64_ROOT}/src/emu")
  set_source_files_properties("${X64RT_SHIM_DIR}/x64rt/src/gate.c"
                              PROPERTIES COMPILE_OPTIONS "${CFLAGS}")

  # 沿用 box64 可执行文件的全部链接设置，只替换执行引擎与运行库位置。
  get_target_property(libraries ${BOX64} LINK_LIBRARIES)
  list(REMOVE_ITEM libraries interpreter dynarec)
  target_link_libraries(rosetta PRIVATE ${libraries})
  get_target_property(options ${BOX64} LINK_OPTIONS)
  if(options)
    target_link_options(rosetta PRIVATE ${options})
  endif()
  get_target_property(flags ${BOX64} LINK_FLAGS)
  if(flags)
    set_property(TARGET rosetta APPEND_STRING PROPERTY LINK_FLAGS "${flags}")
  endif()
  set_target_properties(rosetta PROPERTIES ENABLE_EXPORTS ON)
  add_dependencies(rosetta WRAPPERS)
  # DT_RPATH（而非 DT_RUNPATH）对 glibc 内部 dlopen 的 libnss 等依赖同样生效。
  target_link_options(rosetta PRIVATE
    "LINKER:--disable-new-dtags" "LINKER:-rpath,${X64RT_LIBRARY_DIR}")
  # Zig 0.16 会把自定义 dynamic linker 传给其 libc 子编译而失败，链接后再设置。
  find_program(PATCHELF patchelf REQUIRED)
  add_custom_command(TARGET rosetta POST_BUILD
    COMMAND "${PATCHELF}" --set-interpreter "${X64RT_LIBRARY_DIR}/ld-linux-aarch64.so.1"
            "$<TARGET_FILE:rosetta>"
    VERBATIM)
endfunction()
