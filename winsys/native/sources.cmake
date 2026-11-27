include(ExternalProject)
include("${CMAKE_CURRENT_LIST_DIR}/archives.cmake")

find_program(WINSYS_PATCH patch REQUIRED)
set(mg_patch "${CMAKE_CURRENT_LIST_DIR}/patches/mobileglues-shader-source-count.patch")
set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS "${mg_patch}")
file(SHA256 "${mg_patch}" mg_patch_hash)
set(upstream "${CMAKE_CURRENT_BINARY_DIR}/mobileglues-src-${mg_patch_hash}")
winsys_archive_url(mobileglues_url mobileglues MobileGL-Dev/MobileGlues 97558a69157b033b890958b1e49258c5b51a80c6)
FetchContent_Populate(mobileglues URL "${mobileglues_url}"
    URL_HASH SHA256=63f5e0721c04101a692dcaeb2c6c0f5ea966b3f96e423026590399360f13769a
    SOURCE_DIR "${upstream}" SUBBUILD_DIR "${CMAKE_CURRENT_BINARY_DIR}/mobileglues-prepare-${mg_patch_hash}"
    PATCH_COMMAND "${WINSYS_PATCH}" -f -F 0 -p1 -i "${mg_patch}")
set(mg "${upstream}/MobileGlues-cpp")
winsys_source(glslang KhronosGroup/glslang f5f664dee8146676b04a332a7233959fc3ce9681
    c69d1d5b7c40024f001b7e82f93bb51cfe657d1357feed8a103609d8bdd177a5 "${mg}/3rdparty/glslang")
winsys_source(spirv-cross KhronosGroup/SPIRV-Cross a0fba56c34a6700f1724bf9b751da5b488a3775c
    1e79592b0a498ffb854f7d71e0d5811fcedb87a25201644bbf5dbba438e01264 "${mg}/3rdparty/SPIRV-Cross")
winsys_source(xxhash stbrumme/xxhash c2866db364b6ea3a11933e62235ddc166ba18565
    ff7015b5b7de6c9d92b287e5ad33646c58366984b1cd215c11746f347ecbbc86 "${mg}/3rdparty/xxhash")
winsys_source(flat-hash-map MobileGL-Dev/flat_hash_map 21c1cec95abee1beef827e4a7c95f692875d9594
    ca84e3e5f5fa2c12939b2823e82bd7db90f2e9290dfd7f5c28bd45bbe4a9ee18 "${mg}/include/ska")

winsys_source(vulkan-headers KhronosGroup/Vulkan-Headers v1.3.275
    7161da645dbd33fd4ea61eec08e0d77389a640010acbf4afc00234f84df9b314 "${CMAKE_BINARY_DIR}/vulkan-headers")

set(mobileglues_so "${winsys_libdir}/libmobileglues.so")
ExternalProject_Add(mobileglues-build SOURCE_DIR "${mg}" BINARY_DIR "${CMAKE_BINARY_DIR}/mobileglues-${mg_patch_hash}"
    DOWNLOAD_COMMAND "" UPDATE_COMMAND "" INSTALL_COMMAND ""
    CMAKE_ARGS "-DCMAKE_C_COMPILER=${CMAKE_C_COMPILER}" "-DCMAKE_CXX_COMPILER=${CMAKE_CXX_COMPILER}"
        "-DCMAKE_CXX_FLAGS=${CMAKE_CXX_FLAGS} -I${CMAKE_BINARY_DIR}/vulkan-headers/include"
        "-DCMAKE_SHARED_LINKER_FLAGS=${CMAKE_SHARED_LINKER_FLAGS} -Wl,--disable-new-dtags"
        "-DCMAKE_BUILD_TYPE=${CMAKE_BUILD_TYPE}" "-DCMAKE_TOOLCHAIN_FILE=${CMAKE_TOOLCHAIN_FILE}"
        "-DCMAKE_BUILD_WITH_INSTALL_RPATH=ON" "-DCMAKE_INSTALL_RPATH=$ORIGIN/winsys"
        "-DCMAKE_LIBRARY_OUTPUT_DIRECTORY=${winsys_libdir}"
    BUILD_COMMAND "${CMAKE_COMMAND}" --build <BINARY_DIR> --target mobileglues
    BUILD_BYPRODUCTS "${mobileglues_so}")
install(FILES "${mobileglues_so}" DESTINATION "${CMAKE_INSTALL_LIBDIR}")
foreach(component IN ITEMS mobileglues glslang SPIRV-Cross xxhash flat-hash-map)
    if(component STREQUAL mobileglues)
        set(license "${upstream}/LICENSE")
    elseif(component STREQUAL glslang)
        set(license "${mg}/3rdparty/glslang/LICENSE.txt")
    elseif(component STREQUAL flat-hash-map)
        set(license "${mg}/include/ska/LICENSE")
    else()
        set(license "${mg}/3rdparty/${component}/LICENSE")
    endif()
    install(FILES "${license}" DESTINATION "${CMAKE_INSTALL_DATADIR}/licenses/winsys/${component}")
endforeach()
