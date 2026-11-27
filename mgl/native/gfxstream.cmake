option(MGL_BUILD_GFXSTREAM_WINDOW "Build the Linux guest encoder libraries and native-window companion" ON)
if(MGL_BUILD_GFXSTREAM_WINDOW)
    find_program(BAZEL NAMES bazelisk bazel REQUIRED)
    set(gfx_commit 5c921810f47e4075b282ec505a13ff29f1afedf1)
    set(gfx "${CMAKE_CURRENT_BINARY_DIR}/gfxstream-${gfx_commit}")
    mgl_source(gfxstream google/gfxstream ${gfx_commit}
        c2a0fa7fdbf6647baf1ec5d51f02e21a6e96943e2984ed278bd572ce90560316 "${gfx}")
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
        list(APPEND outputs "${mgl_libdir}/mgl/${name}")
        list(APPEND copies COMMAND "${CMAKE_COMMAND}" -E copy
            "${gfx_output}/bazel-bin/${path}" "${mgl_libdir}/mgl/${name}")
    endforeach()
    add_custom_command(OUTPUT ${outputs}
        COMMAND "${BAZEL}" build ${gfx_flags}
            //guest/egl:gfxstream_guest_egl
            //guest/GLESv1:gfxstream_guest_glesv1
            //guest/GLESv2:gfxstream_guest_glesv2
            //guest/GLESv1_enc:gfxstream_guest_glesv1encoder_shared
            //guest/GLESv2_enc:gfxstream_guest_glesv2encoder_shared
            //guest/OpenglCodecCommon:gfxstream_guest_openglcodeccommon_shared
            //guest/OpenglSystemCommon:gfxstream_guest_openglsystemcommon_shared
        ${copies}
        DEPENDS "${CMAKE_CURRENT_LIST_FILE}"
        WORKING_DIRECTORY "${gfx}" VERBATIM)

    # The stock Linux guest exposes libc++ types at its native-window boundary.
    if(CMAKE_CXX_COMPILER_ID MATCHES "Clang")
        set(window_cxx "${CMAKE_CXX_COMPILER}")
    else()
        find_program(window_cxx NAMES clang++ clang++-20 clang++-19 clang++-18 clang++-17 clang++-16 clang++-15 REQUIRED)
    endif()
    set(companion "${mgl_libdir}/mgl/libmgl-window.so")
    file(GLOB_RECURSE window_sources CONFIGURE_DEPENDS gfxstream/src/*.rs gfxstream/include/*.hpp)
    add_custom_command(OUTPUT "${companion}"
        COMMAND "${CMAKE_COMMAND}" -E env "CARGO_TARGET_DIR=${cargo_dir}"
            "CARGO_ENCODED_RUSTFLAGS=-Crelocation-model=pic" "CXX=${window_cxx}"
            "CXXFLAGS=-stdlib=libc++" "CXXSTDLIB=c++" "MGL_BAZEL=${BAZEL}"
            "MGL_GFXSTREAM_SOURCE=${gfx}" "MGL_GFXSTREAM_LIBDIR=${mgl_libdir}/mgl"
            "${CARGO}" build --manifest-path "${CMAKE_CURRENT_SOURCE_DIR}/gfxstream/Cargo.toml"
            --locked --release --target "${MGL_RUST_TARGET}"
        COMMAND "${CMAKE_COMMAND}" -E copy
            "${cargo_dir}/${MGL_RUST_TARGET}/release/libmgl_window.so" "${companion}"
        DEPENDS ${outputs} ${window_sources} gfxstream/api.rs gfxstream/build.rs gfxstream/Cargo.toml ../Cargo.toml ../Cargo.lock
        WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}" VERBATIM)
    add_custom_target(mgl-window ALL DEPENDS "${companion}")
    install(FILES ${outputs} "${companion}" DESTINATION "${CMAKE_INSTALL_LIBDIR}/mgl")
    install(FILES "${gfx}/LICENSE" DESTINATION "${CMAKE_INSTALL_DATADIR}/licenses/mgl/gfxstream")
endif()
