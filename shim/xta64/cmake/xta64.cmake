# 作为 CMAKE_PROJECT_INCLUDE 注入 Box64 自身的 CMakeLists：Box64 的源码清单、宏与
# 链接设置只在它的 CMakeLists 维护。所有目标定义完成后，用其兼容层目标 mainobj 加
# xta64 的执行入口组成 loader；Box64 的 interpreter 与 dynarec 目标不进入链接。
cmake_language(DEFER DIRECTORY "${CMAKE_SOURCE_DIR}" CALL xta64_add_targets)

function(xta64_add_targets)
  if(DYNAREC OR BOX32)
    message(FATAL_ERROR "xta64 不接入 Box64 的 dynarec 或 BOX32")
  endif()
  if(NOT XTA64_SHIM_DIR OR NOT XTA64_CARGO_TARGET_DIR)
    message(FATAL_ERROR "需要 XTA64_SHIM_DIR 与 XTA64_CARGO_TARGET_DIR")
  endif()

  set(generated "${CMAKE_BINARY_DIR}/xta64")
  add_custom_command(
    OUTPUT "${generated}/shim_execution.h"
    COMMAND "${CMAKE_COMMAND}" -E env "CARGO_TARGET_DIR=${XTA64_CARGO_TARGET_DIR}"
            cargo run --quiet --locked
            --manifest-path "${XTA64_SHIM_DIR}/tools/xta64-bindings/Cargo.toml" --
            header "${generated}/shim_execution.h"
    DEPENDS "${XTA64_SHIM_DIR}/abi/execution.rs"
            "${XTA64_SHIM_DIR}/tools/xta64-bindings/src/main.rs"
    COMMENT "由 shim/abi/execution.rs 生成 /dev/shim 执行接口头文件"
    VERBATIM)

  add_custom_command(
    OUTPUT "${generated}/xta64_wrappers.h"
    COMMAND "${CMAKE_COMMAND}" -E env "CARGO_TARGET_DIR=${XTA64_CARGO_TARGET_DIR}"
            cargo run --quiet --locked
            --manifest-path "${XTA64_SHIM_DIR}/tools/xta64-bindings/Cargo.toml" --
            wrappers "${CMAKE_BINARY_DIR}/compile_commands.json" "${generated}/xta64_wrappers.h"
    DEPENDS "${BOX64_ROOT}/src/wrapped/generated/wrapper.c"
            "${XTA64_SHIM_DIR}/tools/xta64-bindings/src/main.rs"
    COMMENT "由 Box64 的 ARM64 isSimpleWrapper 生成 xta64 bridge 直接调用的 wrapper 清单"
    VERBATIM)

  set(sources run.c execution.c floating.c bridges.c signals.c)
  list(TRANSFORM sources PREPEND "${XTA64_SHIM_DIR}/xta64/src/")
  add_executable(loader ${sources} "${generated}/shim_execution.h" "${generated}/xta64_wrappers.h")
  target_include_directories(loader PRIVATE "${generated}" "${BOX64_ROOT}/src/emu")
  set_source_files_properties(${sources} "${XTA64_SHIM_DIR}/xta64/tests/floating.c"
                              PROPERTIES COMPILE_OPTIONS "${CFLAGS}")
  # 两个信号处理器与 FreeBridge 在 Box64 的定义处改名，其余调用与安装的地址指向 xta64 的
  # 同名包装；Box64 源码不改动。
  set_property(SOURCE "${BOX64_ROOT}/src/libtools/signals.c" APPEND PROPERTY COMPILE_OPTIONS
               "-include" "${XTA64_SHIM_DIR}/xta64/src/signal-bindings.h")
  set_property(SOURCE "${BOX64_ROOT}/src/tools/bridge.c" APPEND PROPERTY COMPILE_OPTIONS
               "-include" "${XTA64_SHIM_DIR}/xta64/src/bridge-bindings.h")

  add_executable(xta64_floating_test "${XTA64_SHIM_DIR}/xta64/tests/floating.c"
                 "${XTA64_SHIM_DIR}/xta64/src/floating.c" "${generated}/shim_execution.h")
  target_include_directories(xta64_floating_test PRIVATE "${generated}" "${BOX64_ROOT}/src/emu"
                             "${XTA64_SHIM_DIR}/xta64/src")

  # 沿用 box64 可执行文件的全部链接设置，只替换执行引擎与运行库位置。
  get_target_property(libraries ${BOX64} LINK_LIBRARIES)
  list(REMOVE_ITEM libraries interpreter dynarec)
  target_link_libraries(loader PRIVATE ${libraries})
  get_target_property(options ${BOX64} LINK_OPTIONS)
  if(options)
    target_link_options(loader PRIVATE ${options})
  endif()
  get_target_property(flags ${BOX64} LINK_FLAGS)
  if(flags)
    set_property(TARGET loader APPEND_STRING PROPERTY LINK_FLAGS "${flags}")
  endif()
  set_target_properties(loader PROPERTIES ENABLE_EXPORTS ON)
  add_dependencies(loader WRAPPERS)
  # DT_RPATH（而非 DT_RUNPATH）对 glibc 内部 dlopen 的 libnss 等依赖同样生效。
  target_link_options(loader PRIVATE
    "LINKER:--disable-new-dtags" "LINKER:-rpath,${XTA64_LIBRARY_DIR}")
  # Zig 0.16 会把自定义 dynamic linker 传给其 libc 子编译而失败，链接后再设置。
  # 同一工具链的 lld 不落实 --disable-new-dtags，RPATH 也在这里强制写回：glibc 内部
  # dlopen 的 libnss 等依赖不继承 RUNPATH。
  find_program(PATCHELF patchelf REQUIRED)
  add_custom_command(TARGET loader POST_BUILD
    COMMAND "${PATCHELF}" --set-interpreter "${XTA64_LIBRARY_DIR}/ld-linux-aarch64.so.1"
            --force-rpath --set-rpath "${XTA64_LIBRARY_DIR}"
            "$<TARGET_FILE:loader>"
    VERBATIM)
endfunction()
