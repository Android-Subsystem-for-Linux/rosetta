find_program(CARGO cargo REQUIRED)
find_program(RUSTC rustc REQUIRED)
execute_process(COMMAND "${RUSTC}" -vV OUTPUT_VARIABLE rust_version COMMAND_ERROR_IS_FATAL ANY)
string(REGEX MATCH "host: ([^ \r\n]+)" _ "${rust_version}")
set(WINSYS_RUST_TARGET "${CMAKE_MATCH_1}" CACHE STRING "Linux guest Rust target")
set(cargo_dir "${CMAKE_BINARY_DIR}/cargo")
set(rust_lib "${cargo_dir}/${WINSYS_RUST_TARGET}/release/libwinsys.a")
file(GLOB_RECURSE rust_sources CONFIGURE_DEPENDS src/*.rs codegen/*.rs)
add_custom_command(OUTPUT "${rust_lib}"
    COMMAND "${CMAKE_COMMAND}" -E env "CARGO_TARGET_DIR=${cargo_dir}" "CARGO_ENCODED_RUSTFLAGS=-Crelocation-model=pic"
        "${CARGO}" build --manifest-path "${CMAKE_CURRENT_SOURCE_DIR}/Cargo.toml"
        --locked --release --target "${WINSYS_RUST_TARGET}"
    DEPENDS ${rust_sources} Cargo.toml build.rs ../Cargo.toml ../Cargo.lock VERBATIM)
add_custom_target(winsys-rust DEPENDS "${rust_lib}")

find_package(X11 REQUIRED COMPONENTS xcb)
add_library(winsys-glx SHARED IMPORTED GLOBAL)
set_target_properties(winsys-glx PROPERTIES IMPORTED_LOCATION "${mobileglues_so}")
add_dependencies(winsys-glx mobileglues-build)
add_library(GL SHARED "${rust_lib}")
add_dependencies(GL winsys-rust)
set_target_properties(GL PROPERTIES LINKER_LANGUAGE C SOVERSION 1
    LIBRARY_OUTPUT_DIRECTORY "${winsys_libdir}" BUILD_WITH_INSTALL_RPATH ON INSTALL_RPATH "$ORIGIN")
target_link_libraries(GL PRIVATE -Wl,--whole-archive "${rust_lib}" -Wl,--no-whole-archive
    winsys-glx X11::X11 X11::xcb dl pthread m)
set(exports "${CMAKE_CURRENT_SOURCE_DIR}/native/glx.map")
target_link_options(GL PRIVATE "-Wl,--version-script=${exports}" -Wl,-Bsymbolic-functions -Wl,-z,defs)
set_property(TARGET GL APPEND PROPERTY LINK_DEPENDS "${exports}")
install(TARGETS GL LIBRARY DESTINATION "${CMAKE_INSTALL_LIBDIR}" NAMELINK_SKIP)

# At runtime dlsym(libGL.so.1) searches its MobileGlues dependency. At link
# time GNU ld requires both providers on the link line for mixed GL/GLX users.
file(GENERATE OUTPUT "${CMAKE_BINARY_DIR}/libGL.link" CONTENT "GROUP ( libGL.so.1 libmobileglues.so )\n")
add_custom_command(TARGET GL POST_BUILD COMMAND "${CMAKE_COMMAND}" -E rm -f "${winsys_libdir}/libGL.so"
    COMMAND "${CMAKE_COMMAND}" -E copy
    "${CMAKE_BINARY_DIR}/libGL.link" "${winsys_libdir}/libGL.so")
install(FILES "${CMAKE_BINARY_DIR}/libGL.link" DESTINATION "${CMAKE_INSTALL_LIBDIR}" RENAME libGL.so)
foreach(name libGLX.so.0 libGLX.so libOpenGL.so.0 libOpenGL.so libEGL.so.1)
    if(name MATCHES "^libGLX")
        set(impl libGL.so.1)
    else()
        set(impl libmobileglues.so)
    endif()
    file(CREATE_LINK "${impl}" "${winsys_libdir}/${name}" SYMBOLIC)
    install(FILES "${winsys_libdir}/${name}" DESTINATION "${CMAKE_INSTALL_LIBDIR}")
endforeach()

# The Linux runtime ABI is libEGL.so.1. Reserving the unversioned SDK name for
# the linker also keeps MobileGlues' own dlopen("libEGL.so") on its private EGL.
file(REMOVE "${winsys_libdir}/libEGL.so")
file(GENERATE OUTPUT "${winsys_libdir}/libEGL.so" CONTENT "INPUT ( libEGL.so.1 )\n")
install(FILES "${winsys_libdir}/libEGL.so" DESTINATION "${CMAKE_INSTALL_LIBDIR}")

set(platform_so "${winsys_libdir}/winsys/libwinsys-platform.so")
file(GLOB_RECURSE platform_sources CONFIGURE_DEPENDS platform/src/*.rs)
add_custom_command(OUTPUT "${platform_so}"
    COMMAND "${CMAKE_COMMAND}" -E env "CARGO_TARGET_DIR=${cargo_dir}" "CARGO_ENCODED_RUSTFLAGS=-Crelocation-model=pic"
        "${CARGO}" build --manifest-path "${CMAKE_CURRENT_SOURCE_DIR}/platform/Cargo.toml"
        --locked --release --target "${WINSYS_RUST_TARGET}"
    COMMAND "${CMAKE_COMMAND}" -E copy "${cargo_dir}/${WINSYS_RUST_TARGET}/release/libwinsys_platform.so" "${platform_so}"
    DEPENDS ${platform_sources} platform/Cargo.toml platform/build.rs gfxstream/api.rs ../Cargo.toml ../Cargo.lock VERBATIM)
add_custom_target(winsys-platform ALL DEPENDS "${platform_so}")
add_dependencies(GL winsys-platform)
install(FILES "${platform_so}" DESTINATION "${CMAKE_INSTALL_LIBDIR}/winsys")
