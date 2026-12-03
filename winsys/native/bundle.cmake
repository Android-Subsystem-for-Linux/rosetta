set(winsys_bundle_dir "${CMAKE_BINARY_DIR}/bundle")
set(winsys_pack_script "${CMAKE_BINARY_DIR}/pack-bundle.cmake")
configure_file(native/pack-bundle.cmake.in "${winsys_pack_script}" @ONLY)

set(bundle_deps mobileglues-build winsys-platform)
if(WINSYS_BUILD_GFXSTREAM_WINDOW)
    list(APPEND bundle_deps gfxstream-guest winsys-window)
endif()
if(TARGET wlroots-rosetta)
    list(APPEND bundle_deps wlroots-rosetta)
endif()

add_custom_target(winsys-guest-bundle
    COMMAND "${CMAKE_COMMAND}" -P "${winsys_pack_script}"
    DEPENDS ${bundle_deps}
    COMMENT "Assembling stripped, zero-symlink Linux guest graphics bundle"
    VERBATIM
)
