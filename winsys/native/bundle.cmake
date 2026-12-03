set(winsys_bundle_dir "${CMAKE_BINARY_DIR}/bundle")
set(winsys_pack_script "${CMAKE_BINARY_DIR}/pack-bundle.cmake")
configure_file(native/pack-bundle.cmake.in "${winsys_pack_script}" @ONLY)

add_custom_target(winsys-guest-bundle
    COMMAND "${CMAKE_COMMAND}" -P "${winsys_pack_script}"
    DEPENDS mobileglues-build winsys-platform wlroots-rosetta gfxstream-guest winsys-window
    COMMENT "Assembling and verifying stripped, zero-symlink Linux guest graphics bundle"
    VERBATIM
)
