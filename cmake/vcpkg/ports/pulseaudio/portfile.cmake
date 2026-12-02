vcpkg_check_linkage(ONLY_DYNAMIC_LIBRARY)

vcpkg_from_github(
    OUT_SOURCE_PATH SOURCE_PATH
    REPO pulseaudio/pulseaudio
    REF "v${VERSION}"
    SHA512 84b5218dca3a6f793eec5427606a09cabcf108a2aad8316c15422c130d76d1ed6de14e93549c6d952e4f33bcd1e7621d30ebaa145986a5e6fc890e0655c00e07
    HEAD_REF master
    PATCHES
        android-embedded.patch
)

file(COPY "${CMAKE_CURRENT_LIST_DIR}/ltdl.h" DESTINATION "${SOURCE_PATH}/src")
file(COPY
    "${CMAKE_CURRENT_LIST_DIR}/android-bionic-compat.h"
    "${CMAKE_CURRENT_LIST_DIR}/android-bionic-compat.c"
    DESTINATION "${SOURCE_PATH}/src/pulsecore"
)

# Use vcpkg's host-built pkgconf so no host pkg-config installation is required.
set(pkgconf_exe "${CURRENT_HOST_INSTALLED_DIR}/tools/pkgconf/pkgconf${VCPKG_HOST_EXECUTABLE_SUFFIX}")
set(ENV{PKG_CONFIG} "${pkgconf_exe}")
set(ENV{PKG_CONFIG_LIBDIR} "${CURRENT_INSTALLED_DIR}/lib/pkgconfig")

vcpkg_configure_meson(
    SOURCE_PATH "${SOURCE_PATH}"
    OPTIONS
        -Dauto_features=disabled
        -Ddaemon=true
        -Dclient=true
        -Dspeex=enabled
        -Ddatabase=simple
        -Ddoxygen=false
        -Dtests=false
        -Dman=false
        -Drunning-from-build-tree=false
        -Dbashcompletiondir=no
        -Dzshcompletiondir=no
)

vcpkg_install_meson()

# Install internal PulseAudio headers and generated config.h for Rosetta's Rust bindgen.
file(INSTALL "${CURRENT_BUILDTREES_DIR}/${TARGET_TRIPLET}-rel/config.h"
    DESTINATION "${CURRENT_PACKAGES_DIR}/include/pulseaudio"
)
vcpkg_replace_string(
    "${CURRENT_PACKAGES_DIR}/include/pulseaudio/config.h"
    "${CURRENT_PACKAGES_DIR}"
    "/usr"
    IGNORE_UNCHANGED
)
vcpkg_replace_string(
    "${CURRENT_PACKAGES_DIR}/include/pulseaudio/config.h"
    "${SOURCE_PATH}"
    "/usr/src/pulseaudio"
    IGNORE_UNCHANGED
)
vcpkg_replace_string(
    "${CURRENT_PACKAGES_DIR}/include/pulseaudio/config.h"
    "${CURRENT_BUILDTREES_DIR}/${TARGET_TRIPLET}-rel"
    "/usr/src/pulseaudio/build"
    IGNORE_UNCHANGED
)
file(INSTALL "${SOURCE_PATH}/src/pulsecore"
    DESTINATION "${CURRENT_PACKAGES_DIR}/include/pulseaudio"
    FILES_MATCHING PATTERN "*.h"
)
file(INSTALL "${SOURCE_PATH}/src/ltdl.h"
    DESTINATION "${CURRENT_PACKAGES_DIR}/include/pulseaudio"
)

file(REMOVE_RECURSE "${CURRENT_PACKAGES_DIR}/debug")

# Collect PulseAudio licenses alongside the installed package.
file(INSTALL "${SOURCE_PATH}/LICENSE"
    DESTINATION "${CURRENT_PACKAGES_DIR}/share/${PORT}"
    RENAME "PulseAudio-LICENSE.txt"
)
file(INSTALL "${SOURCE_PATH}/LGPL"
    DESTINATION "${CURRENT_PACKAGES_DIR}/share/${PORT}"
    RENAME "PulseAudio-LGPL.txt"
)
file(INSTALL "${SOURCE_PATH}/src/pulsecore/filter/LICENSE.WEBKIT"
    DESTINATION "${CURRENT_PACKAGES_DIR}/share/${PORT}"
    RENAME "PulseAudio-WebKit.txt"
)
vcpkg_install_copyright(
    FILE_LIST
        "${SOURCE_PATH}/LICENSE"
        "${SOURCE_PATH}/LGPL"
        "${SOURCE_PATH}/src/pulsecore/filter/LICENSE.WEBKIT"
)
