include(ExternalProject)

find_package(VulkanHeaders CONFIG REQUIRED)
get_target_property(vulkan_headers_include Vulkan::Headers INTERFACE_INCLUDE_DIRECTORIES)
set(vulkan_headers_flags "")
foreach(dir IN LISTS vulkan_headers_include)
    string(APPEND vulkan_headers_flags " -I${dir}")
endforeach()

# MobileGlues 的 rosetta 分支自带 glslang、SPIRV-Cross、xxhash 与 flat_hash_map 子模块。
set(mobileglues "${winsys_third_party}/mobileglues")
set(mg "${mobileglues}/MobileGlues-cpp")
set(mobileglues_so "${winsys_libdir}/libmobileglues.so")
# 源码在子模块里，每次构建都交给子构建自己的增量判断。
# MobileGlues puts $ORIGIN/winsys ahead of $ORIGIN in DT_RPATH so its own dlopen("libEGL.so")
# resolves to our private Wayland EGL platform rather than the application-facing libEGL.
ExternalProject_Add(mobileglues-build SOURCE_DIR "${mg}" BINARY_DIR "${CMAKE_BINARY_DIR}/mobileglues"
    DOWNLOAD_COMMAND "" UPDATE_COMMAND "" INSTALL_COMMAND "" BUILD_ALWAYS ON
    CMAKE_GENERATOR "${CMAKE_GENERATOR}"
    CMAKE_ARGS "-DCMAKE_MAKE_PROGRAM=${CMAKE_MAKE_PROGRAM}"
        "-DCMAKE_TOOLCHAIN_FILE=${WINSYS_GUEST_TOOLCHAIN_FILE}"
        "-DCMAKE_C_FLAGS=${CMAKE_C_FLAGS}"
        "-DCMAKE_CXX_FLAGS=${CMAKE_CXX_FLAGS}${vulkan_headers_flags}"
        "-DCMAKE_EXE_LINKER_FLAGS=${CMAKE_EXE_LINKER_FLAGS}"
        "-DCMAKE_SHARED_LINKER_FLAGS=${CMAKE_SHARED_LINKER_FLAGS} -Wl,--disable-new-dtags"
        "-DCMAKE_BUILD_TYPE=${CMAKE_BUILD_TYPE}"
        "-DCMAKE_BUILD_WITH_INSTALL_RPATH=ON" "-DCMAKE_INSTALL_RPATH=$ORIGIN/winsys:$ORIGIN"
        "-DCMAKE_LIBRARY_OUTPUT_DIRECTORY=${winsys_libdir}"
    BUILD_COMMAND "${CMAKE_COMMAND}" --build <BINARY_DIR> --target mobileglues
    BUILD_BYPRODUCTS "${mobileglues_so}")
install(FILES "${mobileglues_so}" DESTINATION "${CMAKE_INSTALL_LIBDIR}")
foreach(component IN ITEMS mobileglues glslang SPIRV-Cross xxhash flat-hash-map)
    if(component STREQUAL "mobileglues")
        set(license "${mobileglues}/LICENSE")
    elseif(component STREQUAL "glslang")
        set(license "${mg}/3rdparty/glslang/LICENSE.txt")
    elseif(component STREQUAL "flat-hash-map")
        set(license "${mg}/include/ska/LICENSE")
    else()
        set(license "${mg}/3rdparty/${component}/LICENSE")
    endif()
    install(FILES "${license}" DESTINATION "${CMAKE_INSTALL_DATADIR}/licenses/winsys/${component}")
endforeach()
