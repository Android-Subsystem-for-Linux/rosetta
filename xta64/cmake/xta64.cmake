# 作为 CMAKE_PROJECT_INCLUDE 注入 Box64 自身的 CMakeLists：Box64 的源码清单、宏与
# 链接设置只在它的 CMakeLists 维护。所有目标定义完成后，用 mainobj 组成 xta64 的
# 静态库，并把 Box64 的链接设置导出给 Rust 构建；interpreters 与 dynarec 不进入链接。
cmake_language(DEFER DIRECTORY "${CMAKE_SOURCE_DIR}" CALL xta64_add_targets)

function(xta64_add_targets)
  if(DYNAREC OR BOX32)
    message(FATAL_ERROR "xta64 不接入 Box64 的 dynarec 或 BOX32")
  endif()
  if(NOT XTA64_MODULE_DIR OR NOT XTA64_INTEROP_DIR)
    message(FATAL_ERROR "需要 XTA64_MODULE_DIR 与 XTA64_INTEROP_DIR")
  endif()

  # 函数式宏只改名定义；其他翻译单元与信号安装路径仍指向 Rust 导出的同名包装。
  set_property(SOURCE "${BOX64_ROOT}/src/libtools/signals.c" APPEND PROPERTY COMPILE_OPTIONS
               "-include" "${XTA64_MODULE_DIR}/interop/signals.h")
  set_property(SOURCE "${BOX64_ROOT}/src/tools/bridge.c" APPEND PROPERTY COMPILE_OPTIONS
               "-include" "${XTA64_MODULE_DIR}/interop/bridge.h")
  set_property(SOURCE "${BOX64_ROOT}/src/os/sysinfo.c" APPEND PROPERTY COMPILE_OPTIONS
               "-include" "${XTA64_MODULE_DIR}/interop/sysinfo.h")

  # Rust 导出给 Box64 的 C 签名在这里与 Box64 的声明一起编译核对。
  add_library(xta64_abi_check OBJECT "${XTA64_INTEROP_DIR}/xta64_abi_check.c")
  target_include_directories(xta64_abi_check PRIVATE "${XTA64_INTEROP_DIR}")
  set_source_files_properties("${XTA64_INTEROP_DIR}/xta64_abi_check.c"
                              PROPERTIES COMPILE_OPTIONS "${CFLAGS}")

  add_library(xta64_mainobj STATIC
              $<TARGET_OBJECTS:mainobj>
              $<TARGET_OBJECTS:xta64_abi_check>)
  add_dependencies(xta64_mainobj mainobj WRAPPERS xta64_abi_check)

  # 链接库、链接选项与链接标志只取自 Box64 的目标属性。
  get_target_property(libraries ${BOX64} LINK_LIBRARIES)
  get_target_property(options ${BOX64} LINK_OPTIONS)
  get_target_property(flags ${BOX64} LINK_FLAGS)
  if(NOT libraries)
    set(libraries "")
  endif()
  if(NOT options)
    set(options "")
  endif()
  if(NOT flags)
    set(flags "")
  endif()
  file(WRITE "${CMAKE_BINARY_DIR}/xta64_link.txt"
       "LIBRARIES=${libraries}\n"
       "OPTIONS=${options}\n"
       "FLAGS=${flags}\n")
endfunction()
