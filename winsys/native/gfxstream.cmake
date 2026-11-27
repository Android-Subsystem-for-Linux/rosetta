option(WINSYS_BUILD_GFXSTREAM_WINDOW "Build the Linux guest encoder libraries and native-window companion" ON)
if(WINSYS_BUILD_GFXSTREAM_WINDOW)
    find_program(BAZEL NAMES bazelisk bazel REQUIRED)
    set(gfx "${winsys_third_party}/gfxstream")
    set(gfx_output "${CMAKE_CURRENT_BINARY_DIR}/gfxstream-output")
    file(MAKE_DIRECTORY "${gfx_output}")
    if(CMAKE_BUILD_TYPE STREQUAL "Debug")
        set(gfx_mode dbg)
    else()
        set(gfx_mode opt)
    endif()
    set(gfx_flags --lockfile_mode=off "--compilation_mode=${gfx_mode}" "--symlink_prefix=${gfx_output}/bazel-")
    set(gfx_libraries
        guest/egl/libEGL_emulation.so
        guest/GLESv1/libGLESv1_CM_emulation.so guest/GLESv2/libGLESv2_emulation.so
        guest/GLESv1_enc/libGLESv1_enc.so guest/GLESv2_enc/libGLESv2_enc.so
        guest/OpenglCodecCommon/libOpenglCodecCommon.so guest/OpenglSystemCommon/libOpenglSystemCommon.so)
    foreach(path IN LISTS gfx_libraries)
        get_filename_component(name "${path}" NAME)
        list(APPEND outputs "${winsys_libdir}/winsys/${name}")
        list(APPEND copies COMMAND "${CMAKE_COMMAND}" -E copy_if_different
            "${gfx_output}/bazel-bin/${path}" "${winsys_libdir}/winsys/${name}")
    endforeach()
    # 源码在子模块里，每次构建都交给 Bazel 自己的增量判断；未变化的库不改动时间戳。
    add_custom_target(gfxstream-guest
        COMMAND "${BAZEL}" build ${gfx_flags}
            //guest/egl:gfxstream_guest_egl
            //guest/GLESv1:gfxstream_guest_glesv1
            //guest/GLESv2:gfxstream_guest_glesv2
            //guest/GLESv1_enc:gfxstream_guest_glesv1encoder_shared
            //guest/GLESv2_enc:gfxstream_guest_glesv2encoder_shared
            //guest/OpenglCodecCommon:gfxstream_guest_openglcodeccommon_shared
            //guest/OpenglSystemCommon:gfxstream_guest_openglsystemcommon_shared
        ${copies}
        BYPRODUCTS ${outputs}
        WORKING_DIRECTORY "${gfx}" VERBATIM)

    # The stock Linux guest exposes libc++ types at its native-window boundary.
    if(CMAKE_CXX_COMPILER_ID MATCHES "Clang")
        set(window_cxx "${CMAKE_CXX_COMPILER}")
    else()
        find_program(window_cxx NAMES clang++ clang++-20 clang++-19 clang++-18 clang++-17 clang++-16 clang++-15 REQUIRED)
    endif()
    set(window_env "CXX=${window_cxx}" "CXXFLAGS=-stdlib=libc++" "CXXSTDLIB=c++"
        "WINSYS_BAZEL=${BAZEL}" "WINSYS_GFXSTREAM_SOURCE=${gfx}" "WINSYS_GFXSTREAM_LIBDIR=${winsys_libdir}/winsys")
    add_custom_target(winsys-clippy
        COMMAND "${CMAKE_COMMAND}" -E env ${window_env}
            "${CARGO}" clippy --locked --all-targets -p winsys -p winsys-platform -p winsys-window -- -D warnings
        WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}" VERBATIM)
    set(companion "${winsys_libdir}/winsys/libwinsys-window.so")
    file(GLOB_RECURSE window_sources CONFIGURE_DEPENDS gfxstream/src/*.rs gfxstream/include/*.hpp)
    add_custom_command(OUTPUT "${companion}"
        COMMAND "${CMAKE_COMMAND}" -E env "CARGO_TARGET_DIR=${cargo_dir}"
            "CARGO_ENCODED_RUSTFLAGS=-Crelocation-model=pic" ${window_env}
            "${CARGO}" build --manifest-path "${CMAKE_CURRENT_SOURCE_DIR}/gfxstream/Cargo.toml"
            --locked --release --target "${WINSYS_RUST_TARGET}"
        COMMAND "${CMAKE_COMMAND}" -E copy
            "${cargo_dir}/${WINSYS_RUST_TARGET}/release/libwinsys_window.so" "${companion}"
        DEPENDS gfxstream-guest ${outputs} ${window_sources} gfxstream/api.rs gfxstream/build.rs gfxstream/Cargo.toml ../Cargo.toml ../Cargo.lock
        WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}" VERBATIM)
    add_custom_target(winsys-window ALL DEPENDS "${companion}")
    install(FILES ${outputs} "${companion}" DESTINATION "${CMAKE_INSTALL_LIBDIR}/winsys")
    install(FILES "${gfx}/LICENSE" DESTINATION "${CMAKE_INSTALL_DATADIR}/licenses/winsys/gfxstream")
endif()
