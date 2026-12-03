cmake_minimum_required(VERSION 3.22.1)
project(wlroots_rosetta VERSION 0.1.0 LANGUAGES C)

include(GNUInstallDirs)
find_package(PkgConfig REQUIRED)
pkg_check_modules(WLROOTS REQUIRED IMPORTED_TARGET wlroots)
pkg_check_modules(WAYLAND_SERVER REQUIRED IMPORTED_TARGET wayland-server)
pkg_check_modules(PIXMAN REQUIRED IMPORTED_TARGET pixman-1)
pkg_check_modules(XKBCOMMON REQUIRED IMPORTED_TARGET xkbcommon)
pkg_check_modules(PROTOBUF_C REQUIRED IMPORTED_TARGET libprotobuf-c)

find_program(WAYLAND_SCANNER wayland-scanner REQUIRED)
find_program(PROTOC_C protoc-c REQUIRED)

# Prefer static libprotobuf-c.a so guest containers using stock labwc do not need
# libprotobuf-c1 installed via apt.
find_library(PROTOBUF_C_STATIC_LIB NAMES libprotobuf-c.a)

get_filename_component(ROSETTA_PROTO_ROOT "${CMAKE_CURRENT_SOURCE_DIR}/../../proto/src/main/proto" ABSOLUTE)
set(DISPLAY_PROTO "${ROSETTA_PROTO_ROOT}/rosetta/display/display.proto")
set(GFXSTREAM_XML "${CMAKE_CURRENT_SOURCE_DIR}/../protocol/rosetta-gfxstream-unstable-v1.xml")

set(GEN_DIR "${CMAKE_CURRENT_BINARY_DIR}/generated")
file(MAKE_DIRECTORY "${GEN_DIR}")

set(PROTO_C "${GEN_DIR}/rosetta/display/display.pb-c.c")
set(PROTO_H "${GEN_DIR}/rosetta/display/display.pb-c.h")
add_custom_command(
    OUTPUT "${PROTO_C}" "${PROTO_H}"
    COMMAND "${PROTOC_C}" "--proto_path=${ROSETTA_PROTO_ROOT}" "--c_out=${GEN_DIR}" "${DISPLAY_PROTO}"
    DEPENDS "${DISPLAY_PROTO}"
    COMMENT "Generating protobuf-c bindings for display.proto"
    VERBATIM
)

set(WL_PROTO_H "${GEN_DIR}/rosetta-gfxstream-unstable-v1-protocol.h")
set(WL_PROTO_C "${GEN_DIR}/rosetta-gfxstream-unstable-v1-protocol.c")
add_custom_command(
    OUTPUT "${WL_PROTO_H}"
    COMMAND "${WAYLAND_SCANNER}" server-header "${GFXSTREAM_XML}" "${WL_PROTO_H}"
    DEPENDS "${GFXSTREAM_XML}"
    COMMENT "Generating server header for zwp_rosetta_gfxstream_v1"
    VERBATIM
)
add_custom_command(
    OUTPUT "${WL_PROTO_C}"
    COMMAND "${WAYLAND_SCANNER}" private-code "${GFXSTREAM_XML}" "${WL_PROTO_C}"
    DEPENDS "${GFXSTREAM_XML}"
    COMMENT "Generating protocol glue for zwp_rosetta_gfxstream_v1"
    VERBATIM
)

add_library(wlroots-rosetta SHARED
    control.c
    gfxstream_proto.c
    allocator.c
    renderer.c
    render_pass.c
    output.c
    input.c
    seat_bridge.c
    backend.c
    interpose.c
    "${PROTO_C}"
    "${PROTO_H}"
    "${WL_PROTO_C}"
    "${WL_PROTO_H}"
)

target_include_directories(wlroots-rosetta PRIVATE
    "${CMAKE_CURRENT_SOURCE_DIR}"
    "${GEN_DIR}"
    "${GEN_DIR}/rosetta/display"
    ${PROTOBUF_C_INCLUDE_DIRS}
)
target_compile_definitions(wlroots-rosetta PRIVATE
    _GNU_SOURCE
    WLR_USE_UNSTABLE
)
target_compile_options(wlroots-rosetta PRIVATE
    -std=gnu11
    -Wall
    -Wextra
    -Werror
    -Wno-unused-parameter
)
set_source_files_properties("${PROTO_C}" "${WL_PROTO_C}" PROPERTIES
    COMPILE_OPTIONS "-Wno-error"
)
target_link_libraries(wlroots-rosetta PRIVATE
    PkgConfig::WLROOTS
    PkgConfig::WAYLAND_SERVER
    PkgConfig::PIXMAN
    PkgConfig::XKBCOMMON
    dl
    m
)
if(PROTOBUF_C_STATIC_LIB)
    target_link_libraries(wlroots-rosetta PRIVATE "${PROTOBUF_C_STATIC_LIB}")
    target_link_options(wlroots-rosetta PRIVATE "-Wl,--exclude-libs,libprotobuf-c.a")
else()
    target_link_libraries(wlroots-rosetta PRIVATE PkgConfig::PROTOBUF_C)
endif()

set_target_properties(wlroots-rosetta PROPERTIES
    OUTPUT_NAME "wlroots-rosetta"
    C_VISIBILITY_PRESET hidden
)

install(TARGETS wlroots-rosetta
    LIBRARY DESTINATION "${CMAKE_INSTALL_LIBDIR}"
)

include(CTest)
if(BUILD_TESTING)
    find_program(LABWC_BIN labwc)
    pkg_check_modules(WAYLAND_CLIENT QUIET IMPORTED_TARGET wayland-client)
    pkg_check_modules(WAYLAND_PROTOCOLS QUIET wayland-protocols)
    if(LABWC_BIN AND WAYLAND_CLIENT_FOUND AND WAYLAND_PROTOCOLS_FOUND)
        pkg_get_variable(WL_PROTO_DIR wayland-protocols pkgdatadir)
        set(XDG_XML "${WL_PROTO_DIR}/stable/xdg-shell/xdg-shell.xml")
        set(CLIENT_GFX_H "${GEN_DIR}/rosetta-gfxstream-client.h")
        set(CLIENT_GFX_C "${GEN_DIR}/rosetta-gfxstream-client.c")
        set(CLIENT_XDG_H "${GEN_DIR}/xdg-shell-client.h")
        set(CLIENT_XDG_C "${GEN_DIR}/xdg-shell-client.c")
        add_custom_command(OUTPUT "${CLIENT_GFX_H}"
            COMMAND "${WAYLAND_SCANNER}" client-header "${GFXSTREAM_XML}" "${CLIENT_GFX_H}"
            DEPENDS "${GFXSTREAM_XML}" VERBATIM)
        add_custom_command(OUTPUT "${CLIENT_GFX_C}"
            COMMAND "${WAYLAND_SCANNER}" private-code "${GFXSTREAM_XML}" "${CLIENT_GFX_C}"
            DEPENDS "${GFXSTREAM_XML}" VERBATIM)
        add_custom_command(OUTPUT "${CLIENT_XDG_H}"
            COMMAND "${WAYLAND_SCANNER}" client-header "${XDG_XML}" "${CLIENT_XDG_H}"
            DEPENDS "${XDG_XML}" VERBATIM)
        add_custom_command(OUTPUT "${CLIENT_XDG_C}"
            COMMAND "${WAYLAND_SCANNER}" private-code "${XDG_XML}" "${CLIENT_XDG_C}"
            DEPENDS "${XDG_XML}" VERBATIM)

        add_executable(wlroots-rosetta-labwc-smoke
            tests/labwc_smoke.c
            "${PROTO_C}" "${PROTO_H}"
            "${CLIENT_GFX_C}" "${CLIENT_GFX_H}"
            "${CLIENT_XDG_C}" "${CLIENT_XDG_H}"
        )
        target_include_directories(wlroots-rosetta-labwc-smoke PRIVATE
            "${GEN_DIR}"
            ${PROTOBUF_C_INCLUDE_DIRS}
        )
        target_compile_definitions(wlroots-rosetta-labwc-smoke PRIVATE _GNU_SOURCE)
        target_link_libraries(wlroots-rosetta-labwc-smoke PRIVATE
            PkgConfig::WAYLAND_CLIENT
            PkgConfig::PROTOBUF_C
        )
        add_test(NAME wlroots-rosetta.labwc-smoke
            COMMAND wlroots-rosetta-labwc-smoke "$<TARGET_FILE:wlroots-rosetta>" "${LABWC_BIN}")
        set_tests_properties(wlroots-rosetta.labwc-smoke PROPERTIES TIMEOUT 30)
    endif()
endif()
